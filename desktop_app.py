#!/usr/bin/env python3
"""
CamDeck 64-bit — Native High-Efficiency Pro Desktop Client
(Qt6 + libmpv + go2rtc) for Windows 10/11 (D3D11VA) & macOS (Apple Silicon VideoToolbox).

Features:
  - Zero browser overhead: native 64-bit Qt6 UI + embedded libmpv GPU hardware decoding
  - Maximum screen utilization: 2px zero-waste layout, single slim 28px tile strip,
    instant GPU aspect-fit switching (Fill/No-Black-Bars, Fit 16:9, Stretch), and Immersive Mode (H)
  - Ultra-high efficiency: D3D11VA (Windows) / VideoToolbox (macOS),
    pre-mount Smart Quality (Main HD / Sub SD), native lossless MP4 recording & 4K JPG snapshots
"""

from __future__ import annotations

import atexit
import base64
from enum import Enum
import hashlib
import json
import math
import os
import platform
import re
import shutil
import struct
import subprocess
import sys
import threading
import time
import traceback
import urllib.parse
import urllib.request
import webbrowser
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional


class TileState(Enum):
    CREATED = "created"
    PAUSED = "paused"
    WAITING_HWND = "waiting_hwnd"
    CONNECTING = "connecting"
    WAITING_FRAME = "waiting_frame"
    PLAYING = "playing"
    BACKOFF_RETRY = "backoff_retry"
    DESTROYED = "destroyed"


class GestureState(Enum):
    IDLE = "idle"
    PRESSED = "pressed"
    PANNING = "panning"


class BootState(Enum):
    IDLE = "idle"
    STARTING_ENGINE = "starting_engine"
    NO_ACCOUNT = "no_account"
    FAST_BOOTING = "fast_booting"
    SYNCING_CLOUD = "syncing_cloud"
    RUNNING = "running"
    ENGINE_FAILED = "engine_failed"


class WindowMode(Enum):
    NORMAL = "normal"
    MAXIMIZED = "maximized"
    FULLSCREEN = "fullscreen"

BASE_DIR = Path(__file__).resolve().parent
if str(BASE_DIR) not in sys.path:
    sys.path.insert(0, str(BASE_DIR))

IS_MAC = platform.system() == "Darwin"
IS_WIN = platform.system() == "Windows"
DISPLAY_VERSION = "0.4.4"
_ARCH_LABEL = ("32位" if struct.calcsize("P") == 4 else "64位") if IS_WIN else ("macOS" if IS_MAC else "Linux")
_MONO_FONT = "'Menlo'" if IS_MAC else "'Consolas','SF Mono','Menlo',monospace"
APP_VERSION = "0.4.4"
# Xiaomi MISS hardware playback natively supports 1x (with audio), 4x, and 16x across camera models.
PLAYBACK_SPEEDS = (1, 4, 16)

# Configure Qt plugin path explicitly for embedded Windows Python runtimes (PySide6 x64 / PySide2 x86)
for _qt_pkg in ("PySide6", "PySide2"):
    _pyside_plugins = BASE_DIR / "runtime" / "python" / "Lib" / "site-packages" / _qt_pkg / "plugins"
    if _pyside_plugins.exists():
        os.environ.setdefault("QT_PLUGIN_PATH", str(_pyside_plugins))
        break

import server as backend  # noqa: E402
from micloud import QRLoginSession  # noqa: E402
from mpv_player import (  # noqa: E402
    MPV_END_FILE_REASON_ERROR,
    MPV_END_FILE_REASON_STOP,
    MPV_EVENT_END_FILE,
    MPV_EVENT_FILE_LOADED,
    MPV_EVENT_PLAYBACK_RESTART,
    MPV_EVENT_VIDEO_RECONFIG,
    MPV_RENDER_UPDATE_FRAME,
    MpvPlayer,
    preload_libmpv,
)


def _setup_logging() -> bool:
    is_headless = sys.stdout is None or sys.stderr is None
    if not is_headless:
        return False
    try:
        backend.LOG_DIR.mkdir(parents=True, exist_ok=True)
        log_path = backend.LOG_DIR / "desktop.log"
        if log_path.exists() and log_path.stat().st_size > 5 * 1024 * 1024:
            backup = backend.LOG_DIR / "desktop.log.1"
            try:
                os.replace(log_path, backup)
            except Exception:
                pass
        log_fp = log_path.open("a", encoding="utf-8", buffering=1)
        if sys.stdout is None:
            sys.stdout = log_fp
        if sys.stderr is None:
            sys.stderr = log_fp
    except Exception:
        pass
    return is_headless


def _show_fatal_dialog(title: str, msg: str) -> None:
    if IS_WIN:
        try:
            import ctypes
            ctypes.windll.user32.MessageBoxW(0, msg, title, 0x10)
            return
        except Exception:
            pass
    print(f"[FATAL] {title}: {msg}", file=sys.stderr)


try:
    try:
        from qt_compat import (  # noqa: E402
            IS_QT5,
            QT_API,
            QAbstractSpinBox,
            QApplication,
            QBrush,
            QCheckBox,
            QColor,
            QComboBox,
            QCursor,
            QDialog,
            QEasingCurve,
            QEasingType,
            QEvent,
            QEventType,
            QFileDialog,
            QFont,
            QFontStyleStrategy,
            QFrame,
            QFrameShape,
            QGridLayout,
            QGuiApplication,
            QHBoxLayout,
            QIcon,
            QIconEngine,
            QIconMode,
            QInputDialog,
            QKeySequence,
            QLabel,
            QLineEdit,
            QLineEditEchoMode,
            QLinearGradient,
            QMainWindow,
            QMenu,
            QMessageBox,
            QOpenGLWidget,
            QPainter,
            QPainterPath,
            QPalette,
            QPaletteRole,
            QParallelAnimationGroup,
            QPen,
            QPixmap,
            QPlainTextEdit,
            QPoint,
            QPointF,
            QPolygonF,
            QProgressBar,
            QPropertyAnimation,
            QPushButton,
            QRadialGradient,
            QRect,
            QRectF,
            QRenderHint,
            QScrollArea,
            QShortcut,
            QSize,
            QSizePolicy,
            QSizePolicyType,
            QSlider,
            QSplitter,
            QSurfaceFormat,
            QSurfaceProfile,
            QTabWidget,
            QTextEdit,
            QThread,
            QTimer,
            QVBoxLayout,
            QVariantAnimation,
            QWidget,
            Qt,
            Signal,
            bind_shortcut,
            configure_qt_hidpi,
            event_global_pos,
            event_pos,
            pixmap_load_bytes,
            qt_exec,
        )
    except ModuleNotFoundError as _compat_err:
        if getattr(_compat_err, "name", "") != "qt_compat":
            raise
        # Self-healing fallback when an older installation updates desktop_app.py before qt_compat.py is present.
        import importlib as _importlib

        _qt_core = _importlib.import_module("PySide6" + ".QtCore")
        _qt_gui = _importlib.import_module("PySide6" + ".QtGui")
        _qt_widgets = _importlib.import_module("PySide6" + ".QtWidgets")
        QT_API = "PySide6"
        IS_QT5 = False
        QByteArray = _qt_core.QByteArray
        QEasingCurve = _qt_core.QEasingCurve
        QEvent = _qt_core.QEvent
        QParallelAnimationGroup = _qt_core.QParallelAnimationGroup
        QPoint = _qt_core.QPoint
        QPointF = _qt_core.QPointF
        QPropertyAnimation = _qt_core.QPropertyAnimation
        QRect = _qt_core.QRect
        QRectF = _qt_core.QRectF
        QSize = _qt_core.QSize
        Qt = _qt_core.Qt
        QThread = _qt_core.QThread
        QTimer = _qt_core.QTimer
        QVariantAnimation = _qt_core.QVariantAnimation
        Signal = _qt_core.Signal
        QBrush = _qt_gui.QBrush
        QColor = _qt_gui.QColor
        QCursor = _qt_gui.QCursor
        QFont = _qt_gui.QFont
        QGuiApplication = _qt_gui.QGuiApplication
        QIcon = _qt_gui.QIcon
        QIconEngine = _qt_gui.QIconEngine
        QKeySequence = _qt_gui.QKeySequence
        QLinearGradient = _qt_gui.QLinearGradient
        QPainter = _qt_gui.QPainter
        QPainterPath = _qt_gui.QPainterPath
        QPalette = _qt_gui.QPalette
        QPen = _qt_gui.QPen
        QPixmap = _qt_gui.QPixmap
        QPolygonF = _qt_gui.QPolygonF
        QRadialGradient = _qt_gui.QRadialGradient
        QShortcut = _qt_gui.QShortcut
        QSurfaceFormat = _qt_gui.QSurfaceFormat
        QAbstractSpinBox = _qt_widgets.QAbstractSpinBox
        QApplication = _qt_widgets.QApplication
        QCheckBox = _qt_widgets.QCheckBox
        QComboBox = _qt_widgets.QComboBox
        QDialog = _qt_widgets.QDialog
        QFileDialog = _qt_widgets.QFileDialog
        QFrame = _qt_widgets.QFrame
        QGridLayout = _qt_widgets.QGridLayout
        QHBoxLayout = _qt_widgets.QHBoxLayout
        QInputDialog = _qt_widgets.QInputDialog
        QLabel = _qt_widgets.QLabel
        QLineEdit = _qt_widgets.QLineEdit
        QMainWindow = _qt_widgets.QMainWindow
        QMenu = _qt_widgets.QMenu
        QMessageBox = _qt_widgets.QMessageBox
        QPlainTextEdit = _qt_widgets.QPlainTextEdit
        QProgressBar = _qt_widgets.QProgressBar
        QPushButton = _qt_widgets.QPushButton
        QScrollArea = _qt_widgets.QScrollArea
        QSizePolicy = _qt_widgets.QSizePolicy
        QSlider = _qt_widgets.QSlider
        QSplitter = _qt_widgets.QSplitter
        QTabWidget = _qt_widgets.QTabWidget
        QTextEdit = _qt_widgets.QTextEdit
        QVBoxLayout = _qt_widgets.QVBoxLayout
        QWidget = _qt_widgets.QWidget
        QOpenGLWidget = _importlib.import_module("PySide6" + ".QtOpenGLWidgets").QOpenGLWidget if IS_MAC else None
        QEasingType = QEasingCurve.Type
        QEventType = QEvent.Type
        QFontStyleStrategy = QFont.StyleStrategy
        QFrameShape = QFrame.Shape
        QIconMode = QIcon.Mode
        QLineEditEchoMode = QLineEdit.EchoMode
        QRenderHint = QPainter.RenderHint
        QPaletteRole = QPalette.ColorRole
        QSizePolicyType = QSizePolicy.Policy
        QSurfaceProfile = QSurfaceFormat.OpenGLContextProfile

        def event_pos(ev: Any) -> Any:
            fn = getattr(ev, "position", None) or getattr(ev, "localPos", None) or getattr(ev, "posF", None)
            return fn() if callable(fn) else QPointF(ev.pos())

        def event_global_pos(ev: Any) -> Any:
            fn = getattr(ev, "globalPosition", None) or getattr(ev, "screenPos", None) or getattr(ev, "globalPosF", None)
            return fn() if callable(fn) else QPointF(ev.globalPos())

        def qt_exec(obj: Any, *args: Any) -> Any:
            fn = getattr(obj, "exec", None) or getattr(obj, "exec_")
            return fn(*args)

        def bind_shortcut(parent: Any, key_seq: str, slot: Any) -> Any:
            sc = QShortcut(QKeySequence(key_seq), parent)
            sc.activated.connect(slot)
            return sc

        def pixmap_load_bytes(pm: Any, data: Any) -> bool:
            return bool(data and pm.loadFromData(QByteArray(bytes(data)) if isinstance(data, (bytes, bytearray, memoryview)) else data))

        def configure_qt_hidpi() -> None:
            try:
                QGuiApplication.setHighDpiScaleFactorRoundingPolicy(Qt.HighDpiScaleFactorRoundingPolicy.PassThrough)
            except Exception:
                pass
except Exception as exc:
    _setup_logging()
    _show_fatal_dialog(
        "CamDeck 启动失败",
        f"无法加载 Qt 桌面界面库 (PySide6 / PySide2)：\n{exc}\n\n{traceback.format_exc()}",
    )
    sys.exit(1)


_ICON_CACHE: Dict[str, QIcon] = {}


def _draw_vec_icon_paths(p: QPainter, name: str, color: str) -> None:
    """Draw normalized 16x16 monochrome linear vector icon geometry onto an active QPainter."""
    pen = QPen(QColor(color), 1.5, Qt.PenStyle.SolidLine, Qt.PenCapStyle.RoundCap, Qt.PenJoinStyle.RoundJoin)
    p.setPen(pen)
    p.setBrush(Qt.BrushStyle.NoBrush)

    s = 16.0
    if name == "sidebar":
        p.drawRoundedRect(QRectF(2.2, 3.0, s - 4.4, s - 6.0), 2.0, 2.0)
        p.drawLine(QPointF(6.2, 3.2), QPointF(6.2, s - 3.2))
    elif name == "grid4":
        p.drawRoundedRect(QRectF(2.2, 2.2, 5.0, 5.0), 1.2, 1.2)
        p.drawRoundedRect(QRectF(8.8, 2.2, 5.0, 5.0), 1.2, 1.2)
        p.drawRoundedRect(QRectF(2.2, 8.8, 5.0, 5.0), 1.2, 1.2)
        p.drawRoundedRect(QRectF(8.8, 8.8, 5.0, 5.0), 1.2, 1.2)
    elif name == "hero-lr":
        p.drawRoundedRect(QRectF(2.0, 2.5, 8.0, s - 5.0), 1.4, 1.4)
        p.drawRoundedRect(QRectF(11.4, 2.5, 2.8, 3.0), 0.8, 0.8)
        p.drawRoundedRect(QRectF(11.4, 6.5, 2.8, 3.0), 0.8, 0.8)
        p.drawRoundedRect(QRectF(11.4, 10.5, 2.8, 3.0), 0.8, 0.8)
    elif name == "hero-tb":
        p.drawRoundedRect(QRectF(2.2, 2.2, s - 4.4, 7.6), 1.4, 1.4)
        p.drawRoundedRect(QRectF(2.2, 11.2, 3.2, 2.6), 0.8, 0.8)
        p.drawRoundedRect(QRectF(6.4, 11.2, 3.2, 2.6), 0.8, 0.8)
        p.drawRoundedRect(QRectF(10.6, 11.2, 3.2, 2.6), 0.8, 0.8)
    elif name == "grid1":
        p.drawRoundedRect(QRectF(2.2, 3.0, s - 4.4, s - 6.0), 2.0, 2.0)
    elif name == "grid9":
        for r in range(3):
            for c in range(3):
                p.drawRoundedRect(QRectF(2.2 + c * 4.2, 2.2 + r * 4.2, 3.0, 3.0), 0.7, 0.7)
    elif name == "fit":
        p.drawRoundedRect(QRectF(2.2, 2.8, s - 4.4, s - 5.6), 1.8, 1.8)
        p.drawLine(QPointF(5.0, 5.6), QPointF(7.2, 5.6))
        p.drawLine(QPointF(5.0, 5.6), QPointF(5.0, 7.8))
        p.drawLine(QPointF(11.0, 10.4), QPointF(8.8, 10.4))
        p.drawLine(QPointF(11.0, 10.4), QPointF(11.0, 8.2))
    elif name == "bolt":
        path = QPainterPath()
        path.moveTo(9.2, 1.8)
        path.lineTo(4.0, 8.8)
        path.lineTo(8.0, 8.8)
        path.lineTo(6.8, 14.2)
        path.lineTo(12.0, 7.2)
        path.lineTo(8.0, 7.2)
        path.closeSubpath()
        p.drawPath(path)
    elif name == "history":
        p.drawArc(QRectF(2.6, 2.6, s - 5.2, s - 5.2), 30 * 16, 300 * 16)
        p.drawLine(QPointF(8.0, 5.0), QPointF(8.0, 8.2))
        p.drawLine(QPointF(8.0, 8.2), QPointF(10.6, 9.6))
    elif name == "eye":
        path = QPainterPath()
        path.moveTo(1.8, 8.0)
        path.quadTo(8.0, 2.4, 14.2, 8.0)
        path.quadTo(8.0, 13.6, 1.8, 8.0)
        p.drawPath(path)
        p.drawEllipse(QPointF(8.0, 8.0), 2.1, 2.1)
    elif name == "camera":
        p.drawRoundedRect(QRectF(2.0, 4.4, s - 4.0, s - 7.0), 1.8, 1.8)
        p.drawLine(QPointF(5.4, 4.4), QPointF(6.4, 2.6))
        p.drawLine(QPointF(6.4, 2.6), QPointF(9.6, 2.6))
        p.drawLine(QPointF(9.6, 2.6), QPointF(10.6, 4.4))
        p.drawEllipse(QPointF(8.0, 8.8), 2.3, 2.3)
    elif name == "folder":
        path = QPainterPath()
        path.moveTo(2.2, 4.2)
        path.lineTo(6.4, 4.2)
        path.lineTo(7.8, 5.6)
        path.lineTo(13.8, 5.6)
        path.lineTo(13.8, 12.6)
        path.lineTo(2.2, 12.6)
        path.closeSubpath()
        p.drawPath(path)
    elif name == "expand":
        p.drawLine(QPointF(2.6, 5.8), QPointF(2.6, 2.6))
        p.drawLine(QPointF(2.6, 2.6), QPointF(5.8, 2.6))
        p.drawLine(QPointF(10.2, 2.6), QPointF(13.4, 2.6))
        p.drawLine(QPointF(13.4, 2.6), QPointF(13.4, 5.8))
        p.drawLine(QPointF(2.6, 10.2), QPointF(2.6, 13.4))
        p.drawLine(QPointF(2.6, 13.4), QPointF(5.8, 13.4))
        p.drawLine(QPointF(10.2, 13.4), QPointF(13.4, 13.4))
        p.drawLine(QPointF(13.4, 13.4), QPointF(13.4, 10.2))
    elif name == "volume-off":
        path = QPainterPath()
        path.moveTo(2.4, 6.2)
        path.lineTo(5.0, 6.2)
        path.lineTo(8.2, 3.4)
        path.lineTo(8.2, 12.6)
        path.lineTo(5.0, 9.8)
        path.lineTo(2.4, 9.8)
        path.closeSubpath()
        p.drawPath(path)
        p.drawLine(QPointF(10.6, 6.0), QPointF(13.8, 10.0))
        p.drawLine(QPointF(13.8, 6.0), QPointF(10.6, 10.0))
    elif name == "volume-on":
        path = QPainterPath()
        path.moveTo(2.4, 6.2)
        path.lineTo(5.0, 6.2)
        path.lineTo(8.2, 3.4)
        path.lineTo(8.2, 12.6)
        path.lineTo(5.0, 9.8)
        path.lineTo(2.4, 9.8)
        path.closeSubpath()
        p.drawPath(path)
        p.drawArc(QRectF(8.6, 5.2, 3.6, 5.6), -55 * 16, 110 * 16)
        p.drawArc(QRectF(9.8, 3.4, 4.6, 9.2), -55 * 16, 110 * 16)
    elif name == "record":
        p.drawEllipse(QPointF(8.0, 8.0), 5.2, 5.2)
        p.setBrush(QColor(color))
        p.drawEllipse(QPointF(8.0, 8.0), 2.4, 2.4)
    elif name == "stop":
        p.setBrush(QColor(color))
        p.drawRoundedRect(QRectF(4.2, 4.2, 7.6, 7.6), 1.4, 1.4)
    elif name == "ptz":
        p.drawPolyline(QPolygonF([QPointF(6.2, 4.0), QPointF(8.0, 2.0), QPointF(9.8, 4.0)]))
        p.drawPolyline(QPolygonF([QPointF(6.2, 12.0), QPointF(8.0, 14.0), QPointF(9.8, 12.0)]))
        p.drawPolyline(QPolygonF([QPointF(4.0, 6.2), QPointF(2.0, 8.0), QPointF(4.0, 9.8)]))
        p.drawPolyline(QPolygonF([QPointF(12.0, 6.2), QPointF(14.0, 8.0), QPointF(12.0, 9.8)]))
        p.setBrush(QColor(color))
        p.drawEllipse(QPointF(8.0, 8.0), 1.9, 1.9)
    elif name == "pin":
        p.drawLine(QPointF(8.0, 9.8), QPointF(8.0, 13.8))
        p.drawRoundedRect(QRectF(4.8, 2.6, 6.4, 7.0), 1.6, 1.6)
    elif name == "more":
        p.setBrush(QColor(color))
        for cx in (3.8, 8.0, 12.2):
            p.drawEllipse(QPointF(cx, 8.0), 1.1, 1.1)
    elif name == "refresh":
        p.drawArc(QRectF(2.8, 2.8, s - 5.6, s - 5.6), 40 * 16, 290 * 16)
        p.drawLine(QPointF(11.6, 2.8), QPointF(12.8, 5.4))
        p.drawLine(QPointF(12.8, 5.4), QPointF(10.0, 5.8))
    elif name == "user-plus":
        p.drawEllipse(QPointF(6.5, 5.2), 2.4, 2.4)
        p.drawArc(QRectF(2.2, 9.4, 8.6, 6.4), 0, 180 * 16)
        p.drawLine(QPointF(12.2, 5.6), QPointF(12.2, 10.0))
        p.drawLine(QPointF(10.0, 7.8), QPointF(14.4, 7.8))
    elif name == "close":
        p.drawLine(QPointF(4.0, 4.0), QPointF(12.0, 12.0))
        p.drawLine(QPointF(12.0, 4.0), QPointF(4.0, 12.0))
    elif name == "download":
        p.drawLine(QPointF(8.0, 2.4), QPointF(8.0, 10.2))
        p.drawLine(QPointF(5.2, 7.6), QPointF(8.0, 10.4))
        p.drawLine(QPointF(10.8, 7.6), QPointF(8.0, 10.4))
        p.drawLine(QPointF(3.0, 13.0), QPointF(13.0, 13.0))
    elif name == "win-min":
        p.drawLine(QPointF(3.5, 8.2), QPointF(12.5, 8.2))
    elif name == "win-max":
        p.drawRoundedRect(QRectF(3.6, 3.6, 8.8, 8.8), 1.0, 1.0)
    elif name == "win-restore":
        p.drawRoundedRect(QRectF(3.2, 5.2, 7.4, 7.4), 0.9, 0.9)
        p.drawLine(QPointF(5.4, 5.2), QPointF(5.4, 3.4))
        p.drawLine(QPointF(5.4, 3.4), QPointF(12.6, 3.4))
        p.drawLine(QPointF(12.6, 3.4), QPointF(12.6, 10.6))
        p.drawLine(QPointF(12.6, 10.6), QPointF(10.6, 10.6))
    elif name == "win-close":
        p.drawLine(QPointF(3.8, 3.8), QPointF(12.2, 12.2))
        p.drawLine(QPointF(12.2, 3.8), QPointF(3.8, 12.2))
    elif name == "settings":
        p.drawEllipse(QPointF(8.0, 8.0), 2.3, 2.3)
        p.drawEllipse(QPointF(8.0, 8.0), 5.0, 5.0)
        for deg in range(0, 360, 45):
            rad = math.radians(deg)
            p.drawLine(
                QPointF(8.0 + 5.0 * math.cos(rad), 8.0 + 5.0 * math.sin(rad)),
                QPointF(8.0 + 6.5 * math.cos(rad), 8.0 + 6.5 * math.sin(rad)),
            )
    elif name == "play":
        p.setBrush(QColor(color))
        p.setPen(Qt.PenStyle.NoPen)
        p.drawPolygon(QPolygonF([QPointF(4.8, 3.0), QPointF(13.0, 8.0), QPointF(4.8, 13.0)]))
    elif name == "pause":
        p.setBrush(QColor(color))
        p.setPen(Qt.PenStyle.NoPen)
        p.drawRoundedRect(QRectF(4.0, 3.0, 2.8, 10.0), 0.9, 0.9)
        p.drawRoundedRect(QRectF(9.2, 3.0, 2.8, 10.0), 0.9, 0.9)
    elif name == "plus":
        p.drawLine(QPointF(8.0, 3.5), QPointF(8.0, 12.5))
        p.drawLine(QPointF(3.5, 8.0), QPointF(12.5, 8.0))
    elif name == "minus":
        p.drawLine(QPointF(3.5, 8.0), QPointF(12.5, 8.0))
    elif name == "chev-left":
        p.drawPolyline(QPolygonF([QPointF(10.2, 3.4), QPointF(5.6, 8.0), QPointF(10.2, 12.6)]))
    elif name == "chev-right":
        p.drawPolyline(QPolygonF([QPointF(5.8, 3.4), QPointF(10.4, 8.0), QPointF(5.8, 12.6)]))
    elif name == "sun":
        p.drawEllipse(QPointF(8.0, 8.0), 2.8, 2.8)
        for deg in range(0, 360, 45):
            rad = math.radians(deg)
            p.drawLine(
                QPointF(8.0 + 4.7 * math.cos(rad), 8.0 + 4.7 * math.sin(rad)),
                QPointF(8.0 + 6.4 * math.cos(rad), 8.0 + 6.4 * math.sin(rad)),
            )
    elif name == "moon":
        path = QPainterPath()
        path.moveTo(11.6, 10.6)
        path.arcTo(QRectF(2.8, 2.8, 10.4, 10.4), -35.0, -235.0)
        path.arcTo(QRectF(6.2, 2.0, 8.2, 8.2), 125.0, 130.0)
        path.closeSubpath()
        p.drawPath(path)


class _VectorIconEngine(QIconEngine):
    """Resolution-independent live vector QIconEngine — renders razor-sharp at any 4K/Retina DPR (1x..4x)."""

    def __init__(self, name: str, color: str) -> None:
        super().__init__()
        self._name = name
        self._color = color

    def clone(self) -> QIconEngine:
        return _VectorIconEngine(self._name, self._color)

    def paint(self, painter: QPainter, rect: QRect, mode: QIcon.Mode, state: QIcon.State) -> None:
        if rect.width() <= 0 or rect.height() <= 0:
            return
        painter.save()
        painter.setRenderHint(QRenderHint.Antialiasing, True)
        painter.setRenderHint(QRenderHint.SmoothPixmapTransform, True)
        if mode == QIconMode.Disabled:
            painter.setOpacity(painter.opacity() * 0.42)
        side = min(rect.width(), rect.height())
        ox = rect.x() + (rect.width() - side) / 2.0
        oy = rect.y() + (rect.height() - side) / 2.0
        painter.translate(ox, oy)
        painter.scale(side / 16.0, side / 16.0)
        _draw_vec_icon_paths(painter, self._name, self._color)
        painter.restore()

    def scaledPixmap(self, size: QSize, mode: QIcon.Mode, state: QIcon.State, scale: float) -> QPixmap:
        dpr = max(1.0, float(scale or 1.0))
        w = max(1, int(math.ceil(size.width() * dpr)))
        h = max(1, int(math.ceil(size.height() * dpr)))
        pm = QPixmap(w, h)
        pm.fill(Qt.GlobalColor.transparent)
        pm.setDevicePixelRatio(dpr)
        painter = QPainter(pm)
        self.paint(painter, QRect(0, 0, max(1, size.width()), max(1, size.height())), mode, state)
        painter.end()
        return pm

    def pixmap(self, size: QSize, mode: QIcon.Mode, state: QIcon.State) -> QPixmap:
        app_inst = QGuiApplication.instance()
        dpr = 2.0
        if app_inst is not None and app_inst.primaryScreen() is not None:
            dpr = max(2.0, float(app_inst.primaryScreen().devicePixelRatio()))
        return self.scaledPixmap(size, mode, state, dpr)


def make_vec_icon(name: str, color: str = "#cbd5e1", size: int = 16) -> QIcon:
    """Crisp resolution-independent vector icons via QIconEngine (razor-sharp on 4K/Retina/fractional Win DPI)."""
    key = f"{name}:{color}"
    cached = _ICON_CACHE.get(key)
    if cached is not None:
        return cached
    ico = QIcon(_VectorIconEngine(name, color))
    _ICON_CACHE[key] = ico
    return ico


def _resolve_brand_icon_path() -> Optional[Path]:
    """Pick the newest canonical brand icon from assets."""
    png = BASE_DIR / "assets" / "app_icon.png"
    ico = BASE_DIR / "assets" / "app.ico"
    if png.exists() and ico.exists():
        try:
            pst = png.stat()
            ist = ico.stat()
            if IS_WIN and (ist.st_mtime > pst.st_mtime or pst.st_size < 30_000):
                return ico
        except OSError:
            pass
        return png
    if png.exists():
        return png
    if ico.exists():
        return ico
    return None


def _load_hidpi_pixmap(path: Path, logical_w: int, logical_h: int) -> QPixmap:
    """Load a high-res PNG/ICO asset at native HiDPI pixel ratio (3x-4x) so logos never blur on 4K monitors."""
    app_inst = QGuiApplication.instance()
    dpr = 3.0
    if app_inst is not None and app_inst.primaryScreen() is not None:
        dpr = max(3.0, float(app_inst.primaryScreen().devicePixelRatio()))
    if path.suffix.lower() == ".ico":
        ico = QIcon(str(path))
        avail = ico.availableSizes()
        best_sz = max(avail, key=lambda s: s.width() * s.height()) if avail else QSize(256, 256)
        raw = ico.pixmap(best_sz)
    else:
        raw = QPixmap(str(path))
    if raw.isNull():
        return raw
    tw = max(1, int(round(logical_w * dpr)))
    th = max(1, int(round(logical_h * dpr)))
    scaled = raw.scaled(tw, th, Qt.AspectRatioMode.KeepAspectRatio, Qt.TransformationMode.SmoothTransformation)
    scaled.setDevicePixelRatio(dpr)
    return scaled


def _build_app_window_icon() -> QIcon:
    """Build a crisp multi-resolution window/taskbar icon from canonical app_icon.png / app.ico."""
    src = _resolve_brand_icon_path()
    if src is None:
        return QIcon()
    if src.suffix.lower() == ".ico":
        return QIcon(str(src))
    raw = QPixmap(str(src))
    if not raw.isNull():
        ico = QIcon()
        for sz in (16, 24, 32, 48, 64, 128, 256):
            ico.addPixmap(raw.scaled(sz, sz, Qt.AspectRatioMode.KeepAspectRatio, Qt.TransformationMode.SmoothTransformation))
        return ico
    return QIcon()


THEMES: Dict[str, Dict[str, Any]] = {
    "dark": {
        "page": "#1a1b1f",
        "flute_a": "#18191d",
        "flute_m": "#1b1c20",
        "flute_b": "#1f2025",
        "chrome": "#25262b",
        "well": "#1b1c21",
        "card": "#24262c",
        "card_hover": "#2b2d34",
        "tile_bar": "#222328",
        "tile_bg": "#141518",
        "tile_border": "#2e3037",
        "tile_primary": "rgba(104, 153, 255, 0.52)",
        "tile_flash": "#6899ff",
        "win_frame": "#33353d",
        "ink": "#f3f4f6",
        "ink2": "#9da0a8",
        "ink3": "#73767f",
        "icon": "#d0d2d9",
        "icon_muted": "#9699a2",
        "accent": "#6899ff",
        "line": "rgba(255, 255, 255, 0.085)",
        "line_soft": "rgba(255, 255, 255, 0.07)",
        "line_strong": "#33353d",
        "sep": "#2f3138",
        "badge_bg": "#2c2e35",
        "badge_border": "#3d4049",
        "badge_top": "#4c4f5a",
        "badge_fg": "#f3f4f6",
        "live_badge_bg": "#22242a",
        "live_badge_border": "#34363f",
        "live_badge_fg": "#a6a9b2",
        "online_dot": "#3ac276",
        "offline_dot": "#565862",
        "status_ok": "#3ac276",
        "status_warn": "#e5a93c",
        "status_err": "#eb5547",
        "tl_well": "#15161a",
        "tl_border": "#2b2d35",
        "tl_normal": "#3d4657",
        "tl_motion": "#6899ff",
        "tl_alarm": "#d97757",
        "tl_tick_major": (243, 244, 246, 85),
        "tl_tick_minor": (243, 244, 246, 48),
        "tl_label": (243, 244, 246, 195),
        "tl_hover_line": (104, 153, 255, 165),
        "tl_needle": "#f3f4f6",
        "tl_hover_bg": (32, 33, 39, 238),
        "tl_hover_border": "#3d4049",
        "tl_hover_fg": "#f3f4f6",
        "tl24_track": (255, 255, 255, 16),
        "tl24_tick": (255, 255, 255, 44),
        "tl24_sel": "#6899ff",
        "tl24_cloud": "#d98a36",
        "tl24_local": "#9da0a8",
    },
    "light": {
        "page": "#f1f1ef",
        "flute_a": "#ecece9",
        "flute_m": "#f1f1ef",
        "flute_b": "#f5f5f3",
        "chrome": "#ffffff",
        "well": "#f0f0ee",
        "card": "#ffffff",
        "card_hover": "#fafaf8",
        "tile_bar": "#f9f9f8",
        "tile_bg": "#18191c",
        "tile_border": "#e2e2de",
        "tile_primary": "#608cf7",
        "tile_flash": "#4a7bf2",
        "win_frame": "#d9d9d5",
        "ink": "#1c1d20",
        "ink2": "#6a6b70",
        "ink3": "#909197",
        "icon": "#3b3d42",
        "icon_muted": "#74767c",
        "accent": "#608cf7",
        "line": "rgba(28, 29, 32, 0.08)",
        "line_soft": "rgba(28, 29, 32, 0.065)",
        "line_strong": "#dfdfd9",
        "sep": "#e6e6e2",
        "badge_bg": "#f2f2f0",
        "badge_border": "#e2e2de",
        "badge_top": "#ffffff",
        "badge_fg": "#1c1d20",
        "live_badge_bg": "#f0f0ee",
        "live_badge_border": "#dededa",
        "live_badge_fg": "#4e5056",
        "online_dot": "#3bc36f",
        "offline_dot": "#b8b8b4",
        "status_ok": "#2ca85d",
        "status_warn": "#c47d24",
        "status_err": "#ed5049",
        "tl_well": "#e9e9e6",
        "tl_border": "#d8d8d4",
        "tl_normal": "#c2c7d1",
        "tl_motion": "#5b84f0",
        "tl_alarm": "#d47152",
        "tl_tick_major": (28, 29, 32, 72),
        "tl_tick_minor": (28, 29, 32, 38),
        "tl_label": (28, 29, 32, 180),
        "tl_hover_line": (96, 140, 247, 150),
        "tl_needle": "#1c1d20",
        "tl_hover_bg": (28, 29, 32, 232),
        "tl_hover_border": "#3c3e45",
        "tl_hover_fg": "#ffffff",
        "tl24_track": (28, 29, 32, 14),
        "tl24_tick": (28, 29, 32, 52),
        "tl24_sel": "#608cf7",
        "tl24_cloud": "#c98133",
        "tl24_local": "#6a6b70",
    },
}

CURRENT_THEME: str = "dark"


def tc(key: str) -> Any:
    return THEMES.get(CURRENT_THEME, THEMES["dark"])[key]


def _platform_font_stack() -> str:
    if IS_MAC:
        return '"PingFang SC", "Helvetica Neue", Arial'
    return '"Segoe UI Variable", "Segoe UI", "Microsoft YaHei UI", Arial'


def build_app_qss(theme: str = "dark") -> str:
    font_stack = _platform_font_stack()
    if theme == "light":
        return f"""
/* ===== CamDeck Tactile Hardware Light Theme (Warm Porcelain · Micro-Fluted · Cobalt LED) ===== */
QMainWindow, QDialog, QWidget {{
    background-color: #f1f1ef;
    color: #1c1d20;
    font-family: {font_stack};
    font-size: 12px;
}}
QFrame#sidebar {{
    background-color: #f1f1ef;
    border-right: 1px solid #e4e4e0;
}}
QFrame#topbar {{
    background-color: #ffffff;
    border-bottom: 1px solid #e6e6e2;
}}
QFrame#segGroup {{
    background-color: #efefe9;
    border: 1px solid #e0e0da;
    border-radius: 9px;
}}
QFrame#settingsCard {{
    background-color: #ffffff;
    border: 1px solid #e4e4e0;
    border-radius: 12px;
}}
QFrame#playbackDrawer {{
    background-color: #f1f1ef;
    border-top: 1px solid #e4e4e0;
}}
QFrame#camCard {{
    background-color: #fafaf8;
    border: 1px solid #e6e6e2;
    border-radius: 11px;
}}
QFrame#camCard[playing="true"] {{
    background-color: #ffffff;
    border: 1px solid #deded9;
}}
QFrame#camCard[primaryCard="true"] {{
    background-color: #ffffff;
    border: 1.5px solid #608cf7;
}}
QFrame#camCard:hover {{
    background-color: #ffffff;
    border: 1px solid #cfcfc9;
}}
QFrame#tile {{
    background-color: #18191c;
    border: 1px solid #e2e2de;
    border-radius: 0px;
}}
QFrame#tile[primary="true"] {{
    border: 1px solid #608cf7;
}}
QFrame#tile[flash="true"] {{
    border: 1px solid #4a7bf2;
}}
QFrame#tile[recording="true"] {{
    border: 1px solid #ed5049;
}}
QFrame#tile[dragSource="true"] {{
    border: 2px solid #608cf7;
}}
QFrame#tile[dragTarget="true"] {{
    border: 2px solid #3bc36f;
}}
QWidget#winRoot[framed="true"] {{
    border: 1px solid #d9d9d5;
}}
QWidget#tileBar {{
    background-color: #f9f9f8;
    border-top: 1px solid #e8e8e4;
}}
QCheckBox {{
    spacing: 8px;
    color: #1c1d20;
    background: transparent;
}}
QCheckBox::indicator {{
    width: 16px;
    height: 16px;
    border-radius: 5px;
    border: 1px solid #d2d2cc;
    background: #ffffff;
}}
QCheckBox::indicator:checked {{
    background: #608cf7;
    border: 1px solid #4e7ae6;
}}
/* Tactile matte porcelain keycap buttons */
QPushButton {{
    background-color: #f4f4f2;
    color: #1c1d20;
    border: 1px solid #e2e2de;
    border-bottom-color: #d6d6d1;
    border-radius: 8px;
    padding: 5px 11px;
    outline: none;
}}
QPushButton:hover {{
    background-color: #ffffff;
    border-color: #d0d0ca;
    color: #111214;
}}
QPushButton:pressed {{
    background-color: #eaeae6;
    border-color: #c8c8c2;
}}
QPushButton[primary="true"] {{
    background-color: qlineargradient(x1:0, y1:0, x2:0, y2:1, stop:0 #2b2d32, stop:1 #1c1d20);
    border: 1px solid #18191c;
    color: #ffffff;
    font-weight: 600;
}}
QPushButton[primary="true"]:hover {{
    background-color: #32353b;
}}
QPushButton[primary="true"]:pressed {{
    background-color: #141518;
}}
QPushButton[active="true"] {{
    background-color: #ffffff;
    border: 1px solid #d4d4ce;
    color: #1c1d20;
    font-weight: 600;
}}
QPushButton[accentGreen="true"] {{
    background-color: #edf8f1;
    border: 1px solid #c6e8d2;
    color: #248a4c;
    font-weight: 500;
}}
QPushButton[danger="true"] {{
    background-color: rgba(237, 80, 73, 0.10);
    border: 1px solid rgba(237, 80, 73, 0.34);
    color: #cc3a33;
    font-weight: 600;
}}
QPushButton[tileBtn="true"] {{
    background-color: transparent;
    border: 1px solid transparent;
    border-radius: 6px;
    padding: 0px;
    font-size: 10px;
    color: #6a6b70;
}}
QPushButton[tileBtn="true"]:hover {{
    background-color: rgba(28, 29, 32, 0.06);
    border-color: rgba(28, 29, 32, 0.06);
    color: #1c1d20;
}}
QPushButton[tileBtn="true"][danger="true"] {{
    background-color: rgba(237, 80, 73, 0.12);
    border-color: rgba(237, 80, 73, 0.36);
    color: #cc3a33;
}}
QPushButton[seg="true"] {{
    background-color: transparent;
    border: 1px solid transparent;
    padding: 3px 9px;
    border-radius: 7px;
    font-size: 11.5px;
    color: #6a6b70;
}}
QPushButton[seg="true"]:hover {{
    background-color: rgba(28, 29, 32, 0.045);
    color: #1c1d20;
}}
QPushButton[seg="true"][active="true"] {{
    background-color: #ffffff;
    border: 1px solid #dcdcd7;
    color: #1c1d20;
    font-weight: 600;
}}
QPushButton[iconBtn="true"] {{
    background-color: transparent;
    border: 1px solid transparent;
    padding: 0px;
    border-radius: 7px;
    color: #6a6b70;
}}
QPushButton[iconBtn="true"]:hover {{
    background-color: rgba(28, 29, 32, 0.055);
    color: #1c1d20;
}}
QPushButton[iconBtn="true"][active="true"] {{
    background-color: #ffffff;
    border: 1px solid #dcdcd7;
    color: #1c1d20;
}}
QPushButton[winBtn="true"] {{
    background-color: transparent;
    border: none;
    border-radius: 0px;
    padding: 0px;
    color: #6a6b70;
}}
QPushButton[winBtn="true"]:hover {{
    background-color: rgba(28, 29, 32, 0.06);
    color: #1c1d20;
}}
QPushButton[winClose="true"] {{
    background-color: transparent;
    border: none;
    border-radius: 0px;
    padding: 0px;
    color: #6a6b70;
}}
QPushButton[winClose="true"]:hover {{
    background-color: #ed5049;
    color: #ffffff;
}}
QComboBox, QLineEdit {{
    background-color: #f4f4f2;
    color: #1c1d20;
    border: 1px solid #e0e0da;
    border-radius: 8px;
    padding: 5px 9px;
}}
QComboBox {{
    padding-right: 22px;
}}
QComboBox:hover, QLineEdit:hover {{
    background-color: #ffffff;
    border-color: #cecec8;
}}
QComboBox:focus, QLineEdit:focus {{
    background-color: #ffffff;
    border-color: #608cf7;
}}
QComboBox::drop-down {{
    border: none;
    width: 18px;
}}
QComboBox QAbstractItemView {{
    background-color: #ffffff;
    color: #1c1d20;
    selection-background-color: #f0f0ee;
    selection-color: #1c1d20;
    border: 1px solid #dfdfd9;
    border-radius: 8px;
    padding: 3px;
}}
QMenu {{
    background-color: #ffffff;
    color: #1c1d20;
    border: 1px solid #dfdfd9;
    border-radius: 10px;
    padding: 5px;
}}
QMenu::item {{
    padding: 6px 14px;
    border-radius: 6px;
}}
QMenu::item:selected {{
    background-color: #f2f2f0;
    color: #111214;
}}
QMenu::separator {{
    height: 1px;
    background: #ecece8;
    margin: 4px 8px;
}}
QSlider {{
    background: transparent;
}}
QSlider::groove:horizontal {{
    height: 4px;
    background: #e2e2de;
    border-radius: 2px;
}}
QSlider::sub-page:horizontal {{
    background: #608cf7;
    border-radius: 2px;
}}
QSlider::handle:horizontal {{
    background: #ffffff;
    border: 1px solid #c6c6c0;
    width: 12px;
    height: 12px;
    margin: -4px 0;
    border-radius: 6px;
}}
QSlider[tileVol="true"]::groove:horizontal {{
    height: 3px;
    background: rgba(28, 29, 32, 0.14);
    border-radius: 2px;
}}
QSlider[tileVol="true"]::sub-page:horizontal {{
    background: #3bc36f;
    border-radius: 2px;
}}
QSlider[tileVol="true"]::handle:horizontal {{
    background: #ffffff;
    border: 1px solid #3bc36f;
    width: 10px;
    height: 10px;
    margin: -4px 0;
    border-radius: 5px;
}}
QPushButton[dayTab="true"] {{
    background-color: transparent;
    color: #6a6b70;
    border: 1px solid transparent;
    border-radius: 6px;
    padding: 2px 9px;
    font-size: 11px;
    font-weight: 500;
}}
QPushButton[dayTab="true"]:hover {{
    background-color: rgba(28, 29, 32, 0.05);
    color: #1c1d20;
}}
QPushButton[dayTab="true"][active="true"] {{
    background-color: #ffffff;
    color: #1c1d20;
    border-color: #dcdcd7;
    font-weight: 600;
}}
QPushButton[livePill="true"] {{
    background-color: #ffffff;
    color: #6a6b70;
    border: 1px solid #dfdfd9;
    border-radius: 6px;
    padding: 2px 10px;
    font-size: 11px;
    font-weight: 600;
}}
QPushButton[livePill="true"]:hover {{
    background-color: #fafaf8;
    color: #1c1d20;
}}
QPushButton[livePill="true"][active="true"] {{
    background-color: #1c1d20;
    color: #ffffff;
    border-color: #1c1d20;
}}
QPushButton[sdRoundBtn="true"] {{
    background: #ffffff;
    color: #1c1d20;
    border: 1px solid #dcdcd7;
    border-radius: 19px;
    padding: 0px;
}}
QPushButton[sdRoundBtn="true"]:hover {{
    background: #f4f4f2;
    border-color: #c8c8c2;
}}
QScrollArea {{
    border: none;
    background: transparent;
}}
QScrollBar:vertical, QScrollBar:horizontal {{
    background: transparent;
    width: 5px;
    height: 5px;
}}
QScrollBar::handle:vertical, QScrollBar::handle:horizontal {{
    background: rgba(28, 29, 32, 0.16);
    border-radius: 2.5px;
    min-height: 20px;
}}
QScrollBar::handle:vertical:hover, QScrollBar::handle:horizontal:hover {{
    background: rgba(28, 29, 32, 0.28);
}}
QSplitter::handle {{
    background-color: #e6e6e2;
}}
QSplitter::handle:hover {{
    background-color: rgba(28, 29, 32, 0.18);
}}
QTabWidget::pane {{
    border: 1px solid #e4e4e0;
    border-radius: 10px;
    background-color: #ffffff;
}}
QTabBar::tab {{
    background-color: transparent;
    color: #6a6b70;
    padding: 6px 14px;
    border-radius: 7px;
    margin-right: 4px;
}}
QTabBar::tab:selected {{
    background-color: #ffffff;
    color: #1c1d20;
    border: 1px solid #e0e0da;
    font-weight: 600;
}}
"""
    return APP_QSS_DARK.replace(
        'font-family: "Segoe UI Variable", "Segoe UI", "Microsoft YaHei UI", -apple-system, "PingFang SC", sans-serif;',
        f"font-family: {font_stack};",
    )


APP_QSS_DARK = """
/* ===== CamDeck Tactile Hardware Dark Theme (Anodized Graphite · Carbon Fluted · Cobalt LED) ===== */
QMainWindow, QDialog, QWidget {
    background-color: #1a1b1f;
    color: #f3f4f6;
    font-family: "Segoe UI Variable", "Segoe UI", "Microsoft YaHei UI", -apple-system, "PingFang SC", sans-serif;
    font-size: 12px;
}
QFrame#sidebar {
    background-color: #1a1b1f;
    border-right: 1px solid #2e3038;
}
QFrame#topbar {
    background-color: #25262b;
    border-bottom: 1px solid #32343c;
}
QFrame#segGroup {
    background-color: #1a1b20;
    border: 1px solid #31333b;
    border-bottom-color: #272930;
    border-radius: 9px;
}
QFrame#settingsCard {
    background-color: #24262c;
    border: 1px solid #33353e;
    border-top-color: #3a3d47;
    border-radius: 12px;
}
QFrame#playbackDrawer {
    background-color: #1a1b1f;
    border-top: 1px solid #2f3139;
}
QFrame#camCard {
    background-color: #202127;
    border: 1px solid #2d2f37;
    border-radius: 11px;
}
QFrame#camCard[playing="true"] {
    background-color: #24262c;
    border: 1px solid #353740;
}
QFrame#camCard[primaryCard="true"] {
    background-color: #272930;
    border: 1.5px solid rgba(104, 153, 255, 0.72);
}
QFrame#camCard:hover {
    background-color: #2b2d35;
    border: 1px solid #40434e;
}
QFrame#tile {
    background-color: #141518;
    border: 1px solid #2e3037;
    border-radius: 0px;
}
QFrame#tile[primary="true"] {
    border: 1px solid rgba(104, 153, 255, 0.55);
}
QFrame#tile[flash="true"] {
    border: 1px solid #6899ff;
}
QFrame#tile[recording="true"] {
    border: 1px solid #eb5547;
}
QFrame#tile[dragSource="true"] {
    border: 2px solid #6899ff;
}
QFrame#tile[dragTarget="true"] {
    border: 2px solid #3ac276;
}
QWidget#winRoot[framed="true"] {
    border: 1px solid #33353d;
}
QWidget#tileBar {
    background-color: #222328;
    border-top: 1px solid #30323a;
}
QCheckBox {
    spacing: 8px;
    color: #f3f4f6;
    background: transparent;
}
QCheckBox::indicator {
    width: 16px;
    height: 16px;
    border-radius: 5px;
    border: 1px solid #3c3f49;
    background: #1a1b20;
}
QCheckBox::indicator:checked {
    background: #6899ff;
    border: 1px solid #7ea9ff;
}
/* Tactile matte anodized graphite keycap button */
QPushButton {
    background-color: qlineargradient(x1:0, y1:0, x2:0, y2:1, stop:0 #32343c, stop:1 #292b32);
    color: #eceef2;
    border: 1px solid #26282f;
    border-top-color: #434650;
    border-radius: 8px;
    padding: 5px 11px;
    outline: none;
}
QPushButton:hover {
    background-color: qlineargradient(x1:0, y1:0, x2:0, y2:1, stop:0 #3b3e47, stop:1 #30323a);
    border-top-color: #50535f;
    color: #ffffff;
}
QPushButton:pressed {
    background-color: #23252b;
    border-top-color: #2e3038;
}
/* Crisp monochrome primary CTA */
QPushButton[primary="true"] {
    background-color: qlineargradient(x1:0, y1:0, x2:0, y2:1, stop:0 #ffffff, stop:1 #e8eaee);
    border: 1px solid #d4d7de;
    border-top-color: #ffffff;
    color: #18191d;
    font-weight: 600;
}
QPushButton[primary="true"]:hover {
    background-color: #ffffff;
}
QPushButton[primary="true"]:pressed {
    background-color: #d8dbe2;
}
QPushButton[active="true"] {
    background-color: qlineargradient(x1:0, y1:0, x2:0, y2:1, stop:0 #3b3e47, stop:1 #2f3139);
    border: 1px solid #26282f;
    border-top-color: #525562;
    color: #ffffff;
    font-weight: 600;
}
QPushButton[accentGreen="true"] {
    background-color: rgba(58, 194, 118, 0.14);
    border: 1px solid rgba(58, 194, 118, 0.36);
    color: #5ee095;
    font-weight: 500;
}
QPushButton[danger="true"] {
    background-color: rgba(235, 85, 71, 0.18);
    border: 1px solid rgba(235, 85, 71, 0.45);
    color: #ff9c94;
    font-weight: 600;
}
QPushButton[tileBtn="true"] {
    background-color: transparent;
    border: 1px solid transparent;
    border-radius: 6px;
    padding: 0px;
    font-size: 10px;
    color: #9da0a8;
}
QPushButton[tileBtn="true"]:hover {
    background-color: rgba(255, 255, 255, 0.09);
    border-color: rgba(255, 255, 255, 0.08);
    color: #f3f4f6;
}
QPushButton[tileBtn="true"][danger="true"] {
    background-color: rgba(235, 85, 71, 0.22);
    border-color: rgba(235, 85, 71, 0.50);
    color: #ff9c94;
}
QPushButton[seg="true"] {
    background-color: transparent;
    border: 1px solid transparent;
    padding: 3px 9px;
    border-radius: 7px;
    font-size: 11.5px;
    color: #9da0a8;
}
QPushButton[seg="true"]:hover {
    background-color: rgba(255, 255, 255, 0.06);
    color: #f3f4f6;
}
QPushButton[seg="true"][active="true"] {
    background-color: qlineargradient(x1:0, y1:0, x2:0, y2:1, stop:0 #3a3d46, stop:1 #2f3139);
    border: 1px solid #26282f;
    border-top-color: #50535f;
    color: #ffffff;
}
QPushButton[iconBtn="true"] {
    background-color: transparent;
    border: 1px solid transparent;
    padding: 0px;
    border-radius: 7px;
    color: #9da0a8;
}
QPushButton[iconBtn="true"]:hover {
    background-color: rgba(255, 255, 255, 0.075);
    color: #f3f4f6;
}
QPushButton[iconBtn="true"][active="true"] {
    background-color: qlineargradient(x1:0, y1:0, x2:0, y2:1, stop:0 #3a3d46, stop:1 #2f3139);
    border: 1px solid #26282f;
    border-top-color: #50535f;
    color: #ffffff;
}
QPushButton[winBtn="true"] {
    background-color: transparent;
    border: none;
    border-radius: 0px;
    padding: 0px;
    color: #9da0a8;
}
QPushButton[winBtn="true"]:hover {
    background-color: rgba(255, 255, 255, 0.09);
    color: #f3f4f6;
}
QPushButton[winClose="true"] {
    background-color: transparent;
    border: none;
    border-radius: 0px;
    padding: 0px;
    color: #9da0a8;
}
QPushButton[winClose="true"]:hover {
    background-color: #eb5547;
    color: #ffffff;
}
QComboBox, QLineEdit {
    background-color: #1c1d22;
    color: #f3f4f6;
    border: 1px solid #33353e;
    border-radius: 8px;
    padding: 5px 9px;
}
QComboBox {
    padding-right: 22px;
}
QComboBox:hover, QLineEdit:hover {
    border-color: #464955;
}
QComboBox:focus, QLineEdit:focus {
    border-color: #6899ff;
}
QComboBox::drop-down {
    border: none;
    width: 18px;
}
QComboBox QAbstractItemView {
    background-color: #24262c;
    color: #f3f4f6;
    selection-background-color: #343741;
    border: 1px solid #383b45;
    border-radius: 8px;
    padding: 3px;
}
QMenu {
    background-color: #24262c;
    color: #f3f4f6;
    border: 1px solid #383b45;
    border-radius: 10px;
    padding: 5px;
}
QMenu::item {
    padding: 6px 14px;
    border-radius: 6px;
}
QMenu::item:selected {
    background-color: #343741;
    color: #ffffff;
}
QMenu::separator {
    height: 1px;
    background: rgba(255, 255, 255, 0.08);
    margin: 4px 8px;
}
QSlider {
    background: transparent;
}
QSlider::groove:horizontal {
    height: 4px;
    background: #2f3139;
    border-radius: 2px;
}
QSlider::sub-page:horizontal {
    background: #6899ff;
    border-radius: 2px;
}
QSlider::handle:horizontal {
    background: #f3f4f6;
    border: 1px solid #33353e;
    width: 12px;
    height: 12px;
    margin: -4px 0;
    border-radius: 6px;
}
QSlider[tileVol="true"]::groove:horizontal {
    height: 3px;
    background: rgba(255, 255, 255, 0.16);
    border-radius: 2px;
}
QSlider[tileVol="true"]::sub-page:horizontal {
    background: #3ac276;
    border-radius: 2px;
}
QSlider[tileVol="true"]::handle:horizontal {
    background: #f3f4f6;
    border: 1px solid #3ac276;
    width: 10px;
    height: 10px;
    margin: -4px 0;
    border-radius: 5px;
}
QPushButton[dayTab="true"] {
    background-color: transparent;
    color: #8c8f98;
    border: 1px solid transparent;
    border-radius: 6px;
    padding: 2px 9px;
    font-size: 11px;
    font-weight: 500;
}
QPushButton[dayTab="true"]:hover {
    background-color: #2a2c33;
    color: #f3f4f6;
}
QPushButton[dayTab="true"][active="true"] {
    background-color: #32343d;
    color: #ffffff;
    border-color: #464955;
    font-weight: 600;
}
QPushButton[livePill="true"] {
    background-color: #24262c;
    color: #9da0a8;
    border: 1px solid #34363f;
    border-radius: 6px;
    padding: 2px 10px;
    font-size: 11px;
    font-weight: 600;
}
QPushButton[livePill="true"]:hover {
    background-color: #2e3038;
    color: #fafafa;
}
QPushButton[livePill="true"][active="true"] {
    background-color: #f3f4f6;
    color: #18191c;
    border-color: #ffffff;
}
QPushButton[sdRoundBtn="true"] {
    background: qlineargradient(x1:0, y1:0, x2:0, y2:1, stop:0 #383a43, stop:1 #2b2d34);
    color: #f3f4f6;
    border: 1px solid #3f424d;
    border-radius: 19px;
    padding: 0px;
}
QPushButton[sdRoundBtn="true"]:hover {
    background: qlineargradient(x1:0, y1:0, x2:0, y2:1, stop:0 #444752, stop:1 #33353e);
    border-color: #545866;
}
QScrollArea {
    border: none;
    background: transparent;
}
QScrollBar:vertical, QScrollBar:horizontal {
    background: transparent;
    width: 5px;
    height: 5px;
}
QScrollBar::handle:vertical, QScrollBar::handle:horizontal {
    background: rgba(255, 255, 255, 0.14);
    border-radius: 2.5px;
    min-height: 20px;
}
QScrollBar::handle:vertical:hover, QScrollBar::handle:horizontal:hover {
    background: rgba(255, 255, 255, 0.26);
}
QSplitter::handle {
    background-color: #25262c;
}
QSplitter::handle:hover {
    background-color: rgba(255, 255, 255, 0.22);
}
QTabWidget::pane {
    border: 1px solid #33353e;
    border-radius: 10px;
    background-color: #24262c;
}
QTabBar::tab {
    background-color: transparent;
    color: #9da0a8;
    padding: 6px 14px;
    border-radius: 7px;
    margin-right: 4px;
}
QTabBar::tab:selected {
    background-color: #32343d;
    color: #ffffff;
    border: 1px solid #444752;
    font-weight: 600;
}
"""


_FLUTED_TILE_CACHE: Dict[str, QPixmap] = {}


def _fluted_tile_pixmap(theme: Optional[str] = None) -> QPixmap:
    """Return a clean solid matte surface tile for the active theme."""
    key = theme or CURRENT_THEME
    cached = _FLUTED_TILE_CACHE.get(key)
    if cached is not None and not cached.isNull():
        return cached
    pal = THEMES.get(key, THEMES["dark"])
    tile = QPixmap(6, 32)
    tile.fill(QColor(pal["page"]))
    _FLUTED_TILE_CACHE[key] = tile
    return tile


def _paint_fluted_bg(p: QPainter, rect: QRect, theme: Optional[str] = None) -> None:
    """Paint the clean solid matte canvas onto rect (no vertical stripes)."""
    pal = THEMES.get(theme or CURRENT_THEME, THEMES["dark"])
    p.fillRect(rect, QColor(pal["page"]))


def _paint_hardware_pill(
    p: QPainter,
    rect: QRectF,
    checked: bool,
    hovered: bool,
    is_dark: bool,
    *,
    led_color: Optional[str] = None,
    led_always_on: bool = False,
) -> None:
    """Render the industrial tactile hardware pill toggle with cobalt micro-LED dot."""
    p.save()
    p.setRenderHint(QRenderHint.Antialiasing, True)

    h = rect.height()
    r = h / 2.0
    # 1. Recessed pill track
    track_grad = QLinearGradient(rect.left(), rect.top(), rect.left(), rect.bottom())
    if is_dark:
        track_grad.setColorAt(0.0, QColor("#15161a"))
        track_grad.setColorAt(1.0, QColor("#202229"))
        bd_col = QColor("#444753" if hovered else "#32343d")
    else:
        track_grad.setColorAt(0.0, QColor("#e8e8e4"))
        track_grad.setColorAt(1.0, QColor("#f5f5f3"))
        bd_col = QColor("#cbcbc5" if hovered else "#ddddda")

    track_rect = rect.adjusted(0.5, 0.5, -0.5, -0.5)
    p.setBrush(QBrush(track_grad))
    p.setPen(QPen(bd_col, 1.0))
    p.drawRoundedRect(track_rect, r - 0.5, r - 0.5)

    # Subtle bottom outer sheen on dark track for milled-aluminum feel
    if is_dark:
        p.setPen(QPen(QColor(255, 255, 255, 16), 1.0))
        p.setBrush(Qt.BrushStyle.NoBrush)
        p.drawLine(
            QPointF(rect.left() + r * 0.85, rect.bottom() - 0.5),
            QPointF(rect.right() - r * 0.85, rect.bottom() - 0.5),
        )

    # 2. Micro-LED indicator dot on the exposed side opposite the knob
    cy = rect.center().y()
    led_x = rect.left() + h * 0.45 if checked else rect.right() - h * 0.45
    lit = checked or led_always_on
    if lit:
        c_led = QColor(led_color or ("#6899ff" if is_dark else "#608cf7"))
        glow = QRadialGradient(QPointF(led_x, cy), 6.2)
        c_glow = QColor(c_led)
        c_glow.setAlpha(105 if is_dark else 72)
        c_clear = QColor(c_led)
        c_clear.setAlpha(0)
        glow.setColorAt(0.0, c_glow)
        glow.setColorAt(1.0, c_clear)
        p.setPen(Qt.PenStyle.NoPen)
        p.setBrush(QBrush(glow))
        p.drawEllipse(QPointF(led_x, cy), 6.2, 6.2)

        p.setBrush(c_led)
        p.drawEllipse(QPointF(led_x, cy), 2.55, 2.55)
        # Tiny bright optical core
        core = QColor("#d6e5ff" if is_dark else "#b8d0ff")
        p.setBrush(core)
        p.drawEllipse(QPointF(led_x - 0.45, cy - 0.45), 0.9, 0.9)
    else:
        p.setPen(Qt.PenStyle.NoPen)
        p.setBrush(QColor("#3e414b" if is_dark else "#c8c8c3"))
        p.drawEllipse(QPointF(led_x, cy), 2.0, 2.0)

    # 3. Tactile circular thumb / knob
    pad = 2.5
    knob_r = (h - pad * 2.0) / 2.0
    knob_cx = (rect.right() - pad - knob_r) if checked else (rect.left() + pad + knob_r)

    # Soft cast drop shadow under thumb
    p.setPen(Qt.PenStyle.NoPen)
    p.setBrush(QColor(0, 0, 0, 88 if is_dark else 32))
    p.drawEllipse(QPointF(knob_cx, cy + 1.0), knob_r, knob_r)

    knob_grad = QLinearGradient(knob_cx, cy - knob_r, knob_cx, cy + knob_r)
    if is_dark:
        knob_grad.setColorAt(0.0, QColor("#474a55" if hovered else "#3e414b"))
        knob_grad.setColorAt(1.0, QColor("#30323a" if hovered else "#2a2c34"))
        knob_bd = QColor("#202228")
    else:
        knob_grad.setColorAt(0.0, QColor("#ffffff"))
        knob_grad.setColorAt(1.0, QColor("#f5f5f3" if not hovered else "#fbfbf9"))
        knob_bd = QColor("#c8c8c2" if hovered else "#d7d7d2")

    p.setBrush(QBrush(knob_grad))
    p.setPen(QPen(knob_bd, 0.9))
    p.drawEllipse(QPointF(knob_cx, cy), knob_r, knob_r)

    # Specular inner rim highlight on thumb
    if is_dark:
        p.setBrush(Qt.BrushStyle.NoBrush)
        p.setPen(QPen(QColor(255, 255, 255, 34), 0.8))
        p.drawEllipse(QPointF(knob_cx, cy), knob_r - 0.9, knob_r - 0.9)

    p.restore()


class _FlutedFrame(QFrame):
    """QFrame subclass painted with the 6px micro-fluted hardware canvas and crisp hairline edge."""

    def __init__(self, border_side: str = "", parent: Optional[QWidget] = None) -> None:
        super().__init__(parent)
        self._border_side = border_side

    def paintEvent(self, event: Any) -> None:
        p = QPainter(self)
        _paint_fluted_bg(p, event.rect())
        if self._border_side:
            p.setPen(QPen(QColor(tc("line_strong")), 1))
            w, h = self.width(), self.height()
            if self._border_side == "right":
                p.drawLine(w - 1, 0, w - 1, h - 1)
            elif self._border_side == "top":
                p.drawLine(0, 0, w - 1, 0)
            elif self._border_side == "bottom":
                p.drawLine(0, h - 1, w - 1, h - 1)
            elif self._border_side == "left":
                p.drawLine(0, 0, 0, h - 1)
        p.end()


class TactilePillSwitch(QCheckBox):
    """Full-row Settings toggle with left label and right-aligned tactile cobalt-LED pill switch."""

    def __init__(self, text: str = "", parent: Optional[QWidget] = None) -> None:
        super().__init__(text, parent)
        self._hovered = False
        self.setCursor(Qt.CursorShape.PointingHandCursor)
        self.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.setMinimumHeight(28)
        self.setSizePolicy(QSizePolicyType.Expanding, QSizePolicyType.Fixed)

    def sizeHint(self) -> QSize:
        fm = self.fontMetrics()
        w = fm.horizontalAdvance(self.text()) + 64
        return QSize(max(180, w), 28)

    def hitButton(self, pos: Any) -> bool:
        return self.rect().contains(pos)

    def enterEvent(self, event: Any) -> None:
        self._hovered = True
        self.update()
        super().enterEvent(event)

    def leaveEvent(self, event: Any) -> None:
        self._hovered = False
        self.update()
        super().leaveEvent(event)

    def paintEvent(self, _event: Any) -> None:
        p = QPainter(self)
        p.setRenderHint(QRenderHint.Antialiasing, True)
        is_dark = CURRENT_THEME == "dark"
        pw, ph = 42.0, 23.0
        px = self.width() - pw - 1.0
        py = (self.height() - ph) / 2.0

        text_rect = QRectF(0.0, 0.0, max(0.0, px - 12.0), float(self.height()))
        p.setPen(QColor(tc("ink") if self.isEnabled() else tc("ink3")))
        p.drawText(text_rect, int(Qt.AlignmentFlag.AlignVCenter | Qt.AlignmentFlag.AlignLeft), self.text())

        _paint_hardware_pill(
            p,
            QRectF(px, py, pw, ph),
            checked=self.isChecked(),
            hovered=self._hovered,
            is_dark=is_dark,
        )
        p.end()


class TactileThemeSwitch(QPushButton):
    """Topbar monochrome hardware theme toggle pill (Light: left thumb · Dark: right thumb + cobalt LED)."""

    def __init__(self, parent: Optional[QWidget] = None) -> None:
        super().__init__(parent)
        self._hovered = False
        self.setFixedSize(44, 24)
        self.setCursor(Qt.CursorShape.PointingHandCursor)
        self.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.setFlat(True)

    def enterEvent(self, event: Any) -> None:
        self._hovered = True
        self.update()
        super().enterEvent(event)

    def leaveEvent(self, event: Any) -> None:
        self._hovered = False
        self.update()
        super().leaveEvent(event)

    def paintEvent(self, _event: Any) -> None:
        p = QPainter(self)
        is_dark = CURRENT_THEME == "dark"
        _paint_hardware_pill(
            p,
            QRectF(1.0, 0.5, self.width() - 2.0, self.height() - 1.0),
            checked=is_dark,
            hovered=self._hovered,
            is_dark=is_dark,
            led_always_on=True,
        )
        p.end()


class TactileComboBox(QComboBox):
    """QComboBox with crisp hardware double-chevron (⌃⌄) indicator matching the monochrome skin."""

    def paintEvent(self, event: Any) -> None:
        super().paintEvent(event)
        p = QPainter(self)
        p.setRenderHint(QRenderHint.Antialiasing, True)
        pen = QPen(QColor(tc("icon_muted")), 1.25)
        pen.setCapStyle(Qt.PenCapStyle.RoundCap)
        pen.setJoinStyle(Qt.PenJoinStyle.RoundJoin)
        p.setPen(pen)
        cx = self.width() - 11.5
        cy = self.height() / 2.0
        # Up micro-chevron
        p.drawLine(QPointF(cx - 2.6, cy - 1.4), QPointF(cx, cy - 3.9))
        p.drawLine(QPointF(cx, cy - 3.9), QPointF(cx + 2.6, cy - 1.4))
        # Down micro-chevron
        p.drawLine(QPointF(cx - 2.6, cy + 1.4), QPointF(cx, cy + 3.9))
        p.drawLine(QPointF(cx, cy + 3.9), QPointF(cx + 2.6, cy + 1.4))
        p.end()


class WorkerThread(QThread):
    finished_ok = Signal(object)
    failed = Signal(str)

    def __init__(self, fn: Callable[[], Any], parent: Optional[QWidget] = None) -> None:
        super().__init__(parent)
        self._fn = fn

    def run(self) -> None:
        try:
            self.finished_ok.emit(self._fn())
        except Exception as exc:
            self.failed.emit(str(exc))


if IS_MAC and QOpenGLWidget is not None:
    class MpvGLSurface(QOpenGLWidget):
        """Zero-copy Apple Silicon VideoToolbox + OpenGL FBO surface for libmpv on macOS."""

        frame_ready = Signal()
        double_clicked = Signal()
        gl_error = Signal(str)

        def __init__(self, player: MpvPlayer, parent: Optional[QWidget] = None) -> None:
            super().__init__(parent)
            self.player = player
            self.frame_ready.connect(self._on_mpv_update, Qt.ConnectionType.QueuedConnection)
            self.setSizePolicy(QSizePolicyType.Expanding, QSizePolicyType.Expanding)

        def _on_mpv_update(self) -> None:
            flags = self.player.update_opengl_render()
            if flags & MPV_RENDER_UPDATE_FRAME:
                self.update()

        def initializeGL(self) -> None:
            ctx = self.context()
            if ctx is not None and ctx is not getattr(self, "_bound_gl_ctx", None):
                self._bound_gl_ctx = ctx
                try:
                    ctx.aboutToBeDestroyed.connect(self.cleanup_gl)
                except Exception:
                    pass

            def _safe_emit() -> None:
                try:
                    self.frame_ready.emit()
                except RuntimeError:
                    pass

            try:
                self.player.init_opengl_render(_safe_emit)
            except Exception as exc:
                self.gl_error.emit(str(exc))

        def paintGL(self) -> None:
            dpr = self.devicePixelRatioF()
            w = max(1, int(round(self.width() * dpr)))
            h = max(1, int(round(self.height() * dpr)))
            self.player.render_opengl(self.defaultFramebufferObject(), w, h)

        def mouseDoubleClickEvent(self, event: Any) -> None:
            self.double_clicked.emit()
            super().mouseDoubleClickEvent(event)

        def cleanup_gl(self) -> None:
            try:
                self.makeCurrent()
                self.player.free_opengl_render()
                self.doneCurrent()
            except Exception:
                self.player.free_opengl_render()
else:
    MpvGLSurface = None  # type: ignore[assignment]


class PtzJoystickWidget(QWidget):
    """Tactile circular PTZ thumbstick: drag or hold any direction, release to stop immediately."""

    direction_changed = Signal(str)  # "left" | "right" | "up" | "down" | "stop"

    def __init__(self, parent: Optional[QWidget] = None) -> None:
        super().__init__(parent)
        self.setFixedSize(132, 132)
        self.setMouseTracking(True)
        self.setCursor(Qt.CursorShape.OpenHandCursor)
        self._pressed: bool = False
        self._knob_dx: float = 0.0
        self._knob_dy: float = 0.0
        self._active_dir: str = ""
        self._hover_dir: str = ""

    def active_direction(self) -> str:
        return self._active_dir

    def _compute_dir_and_offset(self, x: float, y: float) -> tuple[str, float, float]:
        cx = self.width() / 2.0
        cy = self.height() / 2.0
        dx = x - cx
        dy = y - cy
        dist = math.hypot(dx, dy)
        max_r = 25.0
        if dist > max_r and dist > 0.0:
            scale = max_r / dist
            kx, ky = dx * scale, dy * scale
        else:
            kx, ky = dx, dy
        if dist < 11.0:
            return "", kx, ky
        if abs(dx) >= abs(dy):
            return ("right" if dx > 0 else "left"), kx, ky
        return ("down" if dy > 0 else "up"), kx, ky

    def _set_active_dir(self, new_dir: str) -> None:
        if new_dir == self._active_dir:
            return
        prev = self._active_dir
        self._active_dir = new_dir
        if new_dir:
            self.direction_changed.emit(new_dir)
        elif prev:
            self.direction_changed.emit("stop")

    def reset_to_center(self) -> None:
        was_active = bool(self._active_dir)
        self._pressed = False
        self._knob_dx = 0.0
        self._knob_dy = 0.0
        self._active_dir = ""
        self.setCursor(Qt.CursorShape.OpenHandCursor)
        self.update()
        if was_active:
            self.direction_changed.emit("stop")

    def mousePressEvent(self, ev: Any) -> None:
        if ev.button() == Qt.MouseButton.LeftButton:
            self._pressed = True
            self.setCursor(Qt.CursorShape.ClosedHandCursor)
            d, kx, ky = self._compute_dir_and_offset(float(event_pos(ev).x()), float(event_pos(ev).y()))
            self._knob_dx, self._knob_dy = kx, ky
            self._set_active_dir(d)
            self.update()
            ev.accept()

    def mouseMoveEvent(self, ev: Any) -> None:
        x, y = float(event_pos(ev).x()), float(event_pos(ev).y())
        if self._pressed:
            d, kx, ky = self._compute_dir_and_offset(x, y)
            self._knob_dx, self._knob_dy = kx, ky
            self._set_active_dir(d)
            self.update()
            ev.accept()
        else:
            hd, _, _ = self._compute_dir_and_offset(x, y)
            if hd != self._hover_dir:
                self._hover_dir = hd
                self.update()

    def mouseReleaseEvent(self, ev: Any) -> None:
        if ev.button() == Qt.MouseButton.LeftButton and self._pressed:
            self.reset_to_center()
            ev.accept()

    def leaveEvent(self, _ev: Any) -> None:
        if not self._pressed and self._hover_dir:
            self._hover_dir = ""
            self.update()

    def hideEvent(self, ev: Any) -> None:
        self.reset_to_center()
        super().hideEvent(ev)

    def paintEvent(self, _ev: Any) -> None:
        p = QPainter(self)
        p.setRenderHint(QRenderHint.Antialiasing, True)
        is_dark = CURRENT_THEME == "dark"
        cx = self.width() / 2.0
        cy = self.height() / 2.0
        outer_r = min(cx, cy) - 4.0

        # Outer matte ring
        ring_bg = QColor(28, 30, 36, 232) if is_dark else QColor(246, 246, 244, 240)
        ring_bd = QColor(255, 255, 255, 34) if is_dark else QColor(28, 29, 32, 30)
        inner_well = QColor(18, 19, 23, 220) if is_dark else QColor(232, 232, 228, 225)
        p.setPen(QPen(ring_bd, 1.2))
        p.setBrush(ring_bg)
        p.drawEllipse(QPointF(cx, cy), outer_r, outer_r)

        p.setPen(Qt.PenStyle.NoPen)
        p.setBrush(inner_well)
        p.drawEllipse(QPointF(cx, cy), outer_r - 20.0, outer_r - 20.0)

        # Directional chevrons (up / down / left / right)
        acc = QColor(tc("accent"))
        idle_chev = QColor(243, 244, 246, 105) if is_dark else QColor(28, 29, 32, 105)
        hov_chev = QColor(243, 244, 246, 185) if is_dark else QColor(28, 29, 32, 185)
        chev_dist = outer_r - 11.5
        for d_name, dx, dy, pts in [
            ("up", 0.0, -chev_dist, [(-4.2, 2.2), (0.0, -2.4), (4.2, 2.2)]),
            ("down", 0.0, chev_dist, [(-4.2, -2.2), (0.0, 2.4), (4.2, -2.2)]),
            ("left", -chev_dist, 0.0, [(2.2, -4.2), (-2.4, 0.0), (2.2, 4.2)]),
            ("right", chev_dist, 0.0, [(-2.2, -4.2), (2.4, 0.0), (-2.2, 4.2)]),
        ]:
            col = acc if self._active_dir == d_name else (hov_chev if self._hover_dir == d_name else idle_chev)
            pen = QPen(col, 2.0 if self._active_dir == d_name else 1.6)
            pen.setCapStyle(Qt.PenCapStyle.RoundCap)
            pen.setJoinStyle(Qt.PenJoinStyle.RoundJoin)
            p.setPen(pen)
            p.setBrush(Qt.BrushStyle.NoBrush)
            poly = QPolygonF([QPointF(cx + dx + px, cy + dy + py) for px, py in pts])
            p.drawPolyline(poly)

        # Tactile center thumb knob
        kx = cx + self._knob_dx
        ky = cy + self._knob_dy
        knob_r = 20.0
        knob_bg = QColor("#f3f4f6" if is_dark else "#1c1d20")
        knob_bd = acc if self._active_dir else (QColor(255, 255, 255, 65) if is_dark else QColor(255, 255, 255, 45))
        p.setPen(QPen(knob_bd, 1.8 if self._active_dir else 1.0))
        p.setBrush(knob_bg)
        p.drawEllipse(QPointF(kx, ky), knob_r, knob_r)

        # Subtle center tactile dot
        dot_col = acc if self._active_dir else (QColor(24, 25, 29, 90) if is_dark else QColor(255, 255, 255, 130))
        p.setPen(Qt.PenStyle.NoPen)
        p.setBrush(dot_col)
        p.drawEllipse(QPointF(kx, ky), 3.2, 3.2)
        p.end()


class PtzFloatingOverlay(QWidget):
    """Frameless translucent floating PTZ joystick anchored cleanly above native video surfaces."""

    direction_changed = Signal(str, str)  # (stream_id, direction)
    closed = Signal()

    _DIR_LABELS = {
        "left": "← 向左",
        "right": "→ 向右",
        "up": "↑ 向上",
        "down": "↓ 向下",
        "": "按住拖动 · 松手即停",
    }

    def __init__(self, parent: Optional[QWidget] = None) -> None:
        super().__init__(parent)
        self.setWindowFlags(
            Qt.WindowType.Tool
            | Qt.WindowType.FramelessWindowHint
            | Qt.WindowType.NoDropShadowWindowHint
        )
        self.setAttribute(Qt.WidgetAttribute.WA_TranslucentBackground, True)
        self.setAttribute(Qt.WidgetAttribute.WA_ShowWithoutActivating, True)
        self.setFixedSize(164, 190)
        self._stream_id: str = ""
        self._cam_name: str = ""

        lay = QVBoxLayout(self)
        lay.setContentsMargins(10, 8, 10, 8)
        lay.setSpacing(4)

        head = QHBoxLayout()
        head.setContentsMargins(4, 0, 0, 0)
        head.setSpacing(4)

        self._title_lbl = QLabel("云台摇杆")
        self._title_lbl.setMinimumWidth(0)
        self._title_lbl.setSizePolicy(QSizePolicyType.Ignored, QSizePolicyType.Preferred)
        head.addWidget(self._title_lbl, stretch=1)

        self._close_btn = QPushButton()
        self._close_btn.setFixedSize(20, 20)
        self._close_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self._close_btn.setProperty("iconBtn", True)
        self._close_btn.setToolTip("关闭摇杆 (Esc)")
        self._close_btn.clicked.connect(self._close_panel)
        head.addWidget(self._close_btn)
        lay.addLayout(head)

        self.joystick = PtzJoystickWidget(self)
        self.joystick.direction_changed.connect(self._on_dir)
        lay.addWidget(self.joystick, alignment=Qt.AlignmentFlag.AlignCenter)

        self._hint_lbl = QLabel(self._DIR_LABELS[""])
        self._hint_lbl.setAlignment(Qt.AlignmentFlag.AlignCenter)
        lay.addWidget(self._hint_lbl)
        self.refresh_theme()

    @property
    def stream_id(self) -> str:
        return self._stream_id

    def set_target(self, sid: str, cam_name: str) -> None:
        if self._stream_id != sid:
            self.joystick.reset_to_center()
        self._stream_id = sid
        self._cam_name = cam_name or sid
        self._title_lbl.setText(self._cam_name)
        self._title_lbl.setToolTip(self._cam_name)

    def _on_dir(self, direction: str) -> None:
        key = direction if direction in self._DIR_LABELS else ""
        self._hint_lbl.setText(self._DIR_LABELS[key])
        if self._stream_id:
            self.direction_changed.emit(self._stream_id, direction)

    def _close_panel(self) -> None:
        self.joystick.reset_to_center()
        self.hide()
        self.closed.emit()

    def refresh_theme(self) -> None:
        is_dark = CURRENT_THEME == "dark"
        self._title_lbl.setStyleSheet(f"color:{tc('ink')};font-size:11px;font-weight:600;background:transparent;")
        self._hint_lbl.setStyleSheet(f"color:{tc('ink3')};font-size:10px;background:transparent;")
        hov = "rgba(255,255,255,0.10)" if is_dark else "rgba(28,29,32,0.08)"
        self._close_btn.setStyleSheet(
            f"QPushButton{{background:transparent;border:none;border-radius:10px;padding:0px;}}"
            f"QPushButton:hover{{background:{hov};}}"
        )
        self._close_btn.setIcon(make_vec_icon("close", tc("icon_muted"), 10))
        self._close_btn.setIconSize(QSize(10, 10))
        self.joystick.update()
        self.update()

    def paintEvent(self, _ev: Any) -> None:
        p = QPainter(self)
        p.setRenderHint(QRenderHint.Antialiasing, True)
        is_dark = CURRENT_THEME == "dark"
        bg = QColor(24, 25, 30, 236) if is_dark else QColor(255, 255, 255, 242)
        bd = QColor(255, 255, 255, 28) if is_dark else QColor(28, 29, 32, 26)
        p.setPen(QPen(bd, 1.0))
        p.setBrush(bg)
        p.drawRoundedRect(QRectF(1.0, 1.0, self.width() - 2.0, self.height() - 2.0), 14.0, 14.0)
        p.end()


class PtzPopupDialog(QDialog):
    """Compact PTZ joystick dialog (legacy wrapper around PtzJoystickWidget)."""

    def __init__(self, cam_name: str, on_cmd: Callable[[str], None], parent: Optional[QWidget] = None) -> None:
        super().__init__(parent)
        self.setWindowTitle(f"云台摇杆 · {cam_name}")
        self.setFixedSize(196, 206)
        self._on_cmd = on_cmd
        lay = QVBoxLayout(self)
        lay.setContentsMargins(16, 14, 16, 14)
        lay.setSpacing(8)
        self.joystick = PtzJoystickWidget(self)
        self.joystick.direction_changed.connect(self._on_cmd)
        lay.addWidget(self.joystick, alignment=Qt.AlignmentFlag.AlignCenter)
        hint = QLabel("按住拖动控制 · 松手即停")
        hint.setAlignment(Qt.AlignmentFlag.AlignCenter)
        hint.setStyleSheet(f"color:{tc('ink3')};font-size:11px;background:transparent;")
        lay.addWidget(hint)


class LoginDialog(QDialog):
    """Native Qt6 login dialog supporting Mi Home QR, Xiaomi password+2FA, and passToken."""

    logged_in = Signal(str)

    def __init__(self, go2rtc: backend.Go2RTCManager, region: str, parent: Optional[QWidget] = None) -> None:
        super().__init__(parent)
        self.go2rtc = go2rtc
        self.region = region
        self.qr_session: Optional[QRLoginSession] = None
        self.workers: List[WorkerThread] = []
        self._closed: bool = False

        self.setWindowTitle("登录小米 / 米家账号")
        self.resize(410, 430)

        root = QVBoxLayout(self)
        root.setContentsMargins(14, 14, 14, 14)
        root.setSpacing(10)

        self.tabs = QTabWidget()
        root.addWidget(self.tabs)

        # Tab 1: QR Login
        qr_tab = QWidget()
        qr_lay = QVBoxLayout(qr_tab)
        qr_lay.setAlignment(Qt.AlignmentFlag.AlignCenter)
        qr_lay.setSpacing(12)

        self.qr_img_label = QLabel("正在生成二维码...")
        self.qr_img_label.setFixedSize(216, 216)
        self.qr_img_label.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self.qr_img_label.setStyleSheet("background:#ffffff;color:#111;border-radius:10px;padding:8px;")
        qr_lay.addWidget(self.qr_img_label, alignment=Qt.AlignmentFlag.AlignCenter)

        self.qr_status = QLabel("打开手机「米家 App」扫一扫确认登录")
        self.qr_status.setWordWrap(True)
        self.qr_status.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self.qr_status.setStyleSheet("color:#8b9bb6;font-size:12px;")
        qr_lay.addWidget(self.qr_status)

        self.qr_refresh_btn = QPushButton("刷新二维码")
        self.qr_refresh_btn.setProperty("primary", True)
        self.qr_refresh_btn.clicked.connect(self.start_qr)
        qr_lay.addWidget(self.qr_refresh_btn, alignment=Qt.AlignmentFlag.AlignCenter)
        self.tabs.addTab(qr_tab, "米家扫码登录 (推荐)")

        # Tab 2: Password Login
        pwd_tab = QWidget()
        pwd_lay = QVBoxLayout(pwd_tab)
        pwd_lay.setSpacing(10)

        pwd_lay.addWidget(QLabel("小米账号（手机号 / 邮箱 / 小米 ID）"))
        self.pwd_user = QLineEdit()
        self.pwd_user.setPlaceholderText("例如 13800138000")
        pwd_lay.addWidget(self.pwd_user)

        pwd_lay.addWidget(QLabel("密码"))
        self.pwd_pass = QLineEdit()
        self.pwd_pass.setEchoMode(QLineEditEchoMode.Password)
        self.pwd_pass.setPlaceholderText("输入密码")
        pwd_lay.addWidget(self.pwd_pass)

        def _reset_pwd_challenge() -> None:
            if self._pwd_challenge_field:
                self._pwd_challenge_field = ""
                self.captcha_img.setVisible(False)
                self.captcha_input.setVisible(False)
                self.captcha_input.clear()

        self.pwd_user.textEdited.connect(lambda _t: _reset_pwd_challenge())
        self.pwd_pass.textEdited.connect(lambda _t: _reset_pwd_challenge())

        self.captcha_img = QLabel()
        self.captcha_img.setVisible(False)
        self.captcha_img.setAlignment(Qt.AlignmentFlag.AlignCenter)
        pwd_lay.addWidget(self.captcha_img)

        self.captcha_input = QLineEdit()
        self.captcha_input.setPlaceholderText("输入图形验证码或短信/邮箱验证码")
        self.captcha_input.setVisible(False)
        pwd_lay.addWidget(self.captcha_input)
        self._pwd_challenge_field = ""

        self.pwd_btn = QPushButton("登录")
        self.pwd_btn.setProperty("primary", True)
        self.pwd_btn.clicked.connect(self.submit_password)
        pwd_lay.addWidget(self.pwd_btn)

        self.pwd_msg = QLabel("")
        self.pwd_msg.setWordWrap(True)
        self.pwd_msg.setStyleSheet("color:#fca5a5;font-size:12px;")
        pwd_lay.addWidget(self.pwd_msg)
        pwd_lay.addStretch()
        self.tabs.addTab(pwd_tab, "账号密码")

        # Tab 3: Token Import
        tok_tab = QWidget()
        tok_lay = QVBoxLayout(tok_tab)
        tok_lay.setSpacing(10)

        tok_lay.addWidget(QLabel("小米 User ID"))
        self.tok_uid = QLineEdit()
        self.tok_uid.setPlaceholderText("例如 1234567890")
        tok_lay.addWidget(self.tok_uid)

        tok_lay.addWidget(QLabel("passToken（通常以 V1: 开头）"))
        self.tok_val = QLineEdit()
        self.tok_val.setPlaceholderText("V1:...")
        tok_lay.addWidget(self.tok_val)

        self.tok_btn = QPushButton("保存并登录")
        self.tok_btn.setProperty("primary", True)
        self.tok_btn.clicked.connect(self.save_token)
        tok_lay.addWidget(self.tok_btn)

        self.tok_msg = QLabel("")
        self.tok_msg.setWordWrap(True)
        self.tok_msg.setStyleSheet("color:#fca5a5;font-size:12px;")
        tok_lay.addWidget(self.tok_msg)
        tok_lay.addStretch()
        self.tabs.addTab(tok_tab, "导入 Token")

        self.qr_timer = QTimer(self)
        self.qr_timer.setInterval(1200)
        self.qr_timer.timeout.connect(self._poll_qr)
        self.start_qr()

    def _run_bg(self, fn: Callable[[], Any], on_ok: Callable[[Any], None], on_err: Callable[[str], None]) -> None:
        w = WorkerThread(fn, self)
        self.workers.append(w)
        w.finished_ok.connect(lambda res: on_ok(res) if not self._closed else None)
        w.failed.connect(lambda err: on_err(err) if not self._closed else None)

        def _cleanup(worker: WorkerThread = w) -> None:
            if worker in self.workers:
                self.workers.remove(worker)
            try:
                worker.deleteLater()
            except RuntimeError:
                pass

        w.finished.connect(_cleanup)
        w.start()

    def start_qr(self) -> None:
        self.qr_timer.stop()
        if self.qr_session:
            self.qr_session.stop()
            self.qr_session = None
        self.qr_status.setText("正在获取二维码…")
        self.qr_img_label.setText("加载中…")

        def _job() -> Dict[str, Any]:
            sess = QRLoginSession()
            info = sess.start()
            qr_url = info.get("qr_url", "")
            img_bytes = b""
            if backend._is_allowed_qr_url(qr_url):
                req = urllib.request.Request(qr_url, headers={"User-Agent": "Mozilla/5.0"})
                with urllib.request.urlopen(req, timeout=10) as resp:
                    img_bytes = resp.read()
            return {"sess": sess, "info": info, "img": img_bytes}

        def _ok(res: Dict[str, Any]) -> None:
            self.qr_session = res["sess"]
            pix = QPixmap()
            if res["img"] and pixmap_load_bytes(pix, res["img"]):
                self.qr_img_label.setPixmap(
                    pix.scaled(200, 200, Qt.AspectRatioMode.KeepAspectRatio, Qt.TransformationMode.SmoothTransformation)
                )
            else:
                self.qr_img_label.setText("二维码加载失败")
            self.qr_status.setText("请用手机「米家 App」扫码并点击确认登录...")
            self.qr_timer.start()

        self._run_bg(_job, _ok, lambda e: self.qr_status.setText(f"获取二维码失败: {e}"))

    def _poll_qr(self) -> None:
        if not self.qr_session:
            self.qr_timer.stop()
            return
        info = self.qr_session.to_dict()
        st = info.get("status")
        if st == "success" and self.qr_session.result.get("userId"):
            self.qr_timer.stop()
            res = dict(self.qr_session.result)
            uid = str(res["userId"])
            self.qr_status.setText("扫码成功，正在登录…")

            def _save_and_reload() -> str:
                cfg = backend.load_config()
                cfg.setdefault("accounts", {})[uid] = {
                    "userId": uid,
                    "passToken": res.get("passToken", ""),
                    "ssecurity": res.get("ssecurity", ""),
                    "serviceToken": res.get("serviceToken", ""),
                    "updated_at": time.time(),
                }
                backend.save_config(cfg)
                self.go2rtc.restart()
                return uid

            self._run_bg(
                _save_and_reload,
                lambda u: (self.logged_in.emit(u), self.accept()),
                lambda e: self.qr_status.setText(f"登录失败：{e}"),
            )
        elif st in ("expired", "error"):
            self.qr_timer.stop()
            self.qr_status.setText(info.get("error") or "二维码已过期，请点击刷新重试")

    def submit_password(self) -> None:
        self.pwd_msg.setText("正在登录…")
        if self._pwd_challenge_field:
            payload = {self._pwd_challenge_field: self.captcha_input.text().strip()}
        else:
            payload = {"username": self.pwd_user.text().strip(), "password": self.pwd_pass.text()}
            if not payload["username"] or not payload["password"]:
                self.pwd_msg.setText("请输入账号和密码")
                return

        def _job() -> Dict[str, Any]:
            form = urllib.parse.urlencode(payload).encode("utf-8")
            code, body, _ = self.go2rtc.api_request(
                "/api/xiaomi",
                method="POST",
                body=form,
                content_type="application/x-www-form-urlencoded",
                timeout=30,
            )
            if code == 401:
                return {"challenge": json.loads(body.decode("utf-8", errors="replace"))}
            if 200 <= code < 300:
                cfg = backend.sync_yaml_tokens_to_config()
                uids = sorted(cfg.get("accounts", {}).keys())
                return {"ok": True, "uid": uids[-1] if uids else ""}
            raise RuntimeError(body.decode("utf-8", errors="replace") or f"HTTP {code}")

        def _ok(res: Dict[str, Any]) -> None:
            if res.get("challenge"):
                ch = res["challenge"]
                if ch.get("captcha"):
                    self._pwd_challenge_field = "captcha"
                    pix = QPixmap()
                    if pixmap_load_bytes(pix, base64.b64decode(ch["captcha"])):
                        self.captcha_img.setPixmap(pix)
                        self.captcha_img.setVisible(True)
                    self.captcha_input.setPlaceholderText("输入上图图形验证码")
                    self.captcha_input.clear()
                    self.captcha_input.setVisible(True)
                    self.pwd_msg.setText("请输入图形验证码后再次点击登录")
                elif ch.get("verify_email") or ch.get("verify_phone"):
                    self._pwd_challenge_field = "verify"
                    self.captcha_img.setVisible(False)
                    target = ch.get("verify_email") or ch.get("verify_phone")
                    self.captcha_input.setPlaceholderText(f"输入发送至 {target} 的验证码")
                    self.captcha_input.clear()
                    self.captcha_input.setVisible(True)
                    self.pwd_msg.setText(f"验证码已发送至 {target}，请输入后点击登录")
                else:
                    self._pwd_challenge_field = ""
                    self.pwd_msg.setText(str(ch))
                return
            self._pwd_challenge_field = ""
            self.logged_in.emit(res.get("uid", ""))
            self.accept()

        self._run_bg(_job, _ok, lambda e: self.pwd_msg.setText(f"登录失败: {e}"))

    def save_token(self) -> None:
        uid = self.tok_uid.text().strip()
        tok = self.tok_val.text().strip()
        if not uid or not tok:
            self.tok_msg.setText("请填写 User ID 和 passToken")
            return
        self.tok_msg.setText("正在保存…")

        def _job() -> str:
            cfg = backend.load_config()
            cfg["region"] = self.region
            cfg.setdefault("accounts", {})[uid] = {
                "userId": uid,
                "passToken": tok,
                "updated_at": time.time(),
            }
            backend.save_config(cfg)
            self.go2rtc.restart()
            return uid

        self._run_bg(
            _job,
            lambda u: (self.logged_in.emit(u), self.accept()),
            lambda e: self.tok_msg.setText(f"保存失败: {e}"),
        )

    def _detach_workers(self) -> None:
        self._closed = True
        self.qr_timer.stop()
        if self.qr_session:
            self.qr_session.stop()
            self.qr_session = None
        app_inst = QApplication.instance()
        for w in list(self.workers):
            try:
                if w.isRunning():
                    w.setParent(app_inst)
                    w.finished.connect(w.deleteLater)
                else:
                    w.deleteLater()
            except RuntimeError:
                pass
        self.workers.clear()

    def done(self, result: int) -> None:
        self._detach_workers()
        super().done(result)

    def closeEvent(self, event: Any) -> None:
        self._detach_workers()
        super().closeEvent(event)


def _make_win_surface_mouse_passthrough(parent_hwnd: int) -> None:
    """Disable mouse hit-testing on libmpv's child D3D11 HWND so Qt receives clicks, drags & Ctrl+Wheel."""
    if not IS_WIN or not parent_hwnd:
        return
    try:
        import ctypes
        user32 = ctypes.windll.user32
        WNDENUMPROC = ctypes.WINFUNCTYPE(ctypes.c_bool, ctypes.c_void_p, ctypes.c_void_p)

        def _cb(child_hwnd: int, _lparam: int) -> bool:
            user32.EnableWindow(ctypes.c_void_p(child_hwnd), False)
            return True

        cb = WNDENUMPROC(_cb)
        user32.EnumChildWindows(ctypes.c_void_p(parent_hwnd), cb, 0)
    except Exception:
        pass


class _SolidOverlayWidget(QWidget):
    """Solid or fluted-filled overlay widget safe as a Win32 native HWND child (always erases background on repaint)."""

    def __init__(self, parent: Optional[QWidget] = None) -> None:
        super().__init__(parent)
        self._bg_hex = "#1a1b1f"
        self._fluted = True
        self.setAttribute(Qt.WidgetAttribute.WA_StyledBackground, True)
        self.setAutoFillBackground(True)

    def set_bg_hex(self, hex_color: str, fluted: bool = True) -> None:
        self._bg_hex = hex_color
        self._fluted = fluted
        pal = self.palette()
        pal.setColor(QPaletteRole.Window, QColor(hex_color))
        self.setPalette(pal)
        self.setAutoFillBackground(True)
        self.update()

    def paintEvent(self, event: Any) -> None:
        p = QPainter(self)
        if self._fluted:
            _paint_fluted_bg(p, event.rect())
        else:
            p.fillRect(event.rect(), QColor(self._bg_hex))
        p.end()


def _is_zoom_modifier(mods: Any) -> bool:
    if IS_MAC:
        return bool(mods & (Qt.KeyboardModifier.ControlModifier | Qt.KeyboardModifier.MetaModifier))
    return bool(mods & Qt.KeyboardModifier.ControlModifier)


def _video_display_size(
    widget_w: float,
    widget_h: float,
    video_w: float = 0.0,
    video_h: float = 0.0,
    fit_mode: str = "contain",
) -> tuple[float, float]:
    """Return unzoomed video display dimensions (vw, vh) inside a (widget_w, widget_h) viewport."""
    w = max(1.0, float(widget_w))
    h = max(1.0, float(widget_h))
    if video_w <= 0.0 or video_h <= 0.0 or fit_mode == "stretch":
        return w, h
    vid_ar = float(video_w) / float(video_h)
    win_ar = w / h
    if fit_mode == "fill":
        if win_ar > vid_ar:
            return w, w / vid_ar
        return h * vid_ar, h
    if win_ar > vid_ar:
        return h * vid_ar, h
    return w, w / vid_ar


def compute_cursor_zoom_pan(
    old_zoom: float,
    new_zoom: float,
    pan_x: float,
    pan_y: float,
    cursor_x: Optional[float],
    cursor_y: Optional[float],
    widget_w: float,
    widget_h: float,
    video_w: float = 0.0,
    video_h: float = 0.0,
    fit_mode: str = "contain",
) -> tuple[float, float]:
    """Compute mpv (video-pan-x, video-pan-y) that keeps the video pixel under (cursor_x, cursor_y) anchored."""
    s1 = 2.0 ** max(0.0, float(old_zoom))
    s2 = 2.0 ** max(0.0, float(new_zoom))
    w = max(1.0, float(widget_w))
    h = max(1.0, float(widget_h))
    vw, vh = _video_display_size(w, h, video_w, video_h, fit_mode)

    new_px = float(pan_x)
    new_py = float(pan_y)
    if cursor_x is not None and cursor_y is not None:
        cx = max(0.0, min(w, float(cursor_x)))
        cy = max(0.0, min(h, float(cursor_y)))
        ux = (cx - w * 0.5) / vw
        uy = (cy - h * 0.5) / vh
        inv_delta = (1.0 / s2) - (1.0 / s1)
        new_px = new_px + ux * inv_delta
        new_py = new_py + uy * inv_delta

    max_px = max(0.0, (s2 * vw - w) / (2.0 * s2 * vw))
    max_py = max(0.0, (s2 * vh - h) / (2.0 * s2 * vh))
    new_px = max(-max_px, min(max_px, new_px))
    new_py = max(-max_py, min(max_py, new_py))
    return new_px, new_py


class CameraTileWidget(QFrame):
    """Maximum-utilization camera tile: pure full-bleed video + single slim 28px bar (hideable in immersive mode)."""

    promote_requested = Signal(str)
    maximize_requested = Signal(str)
    playback_requested = Signal(str)
    close_requested = Signal(str)
    quality_requested = Signal(str, str)
    ptz_requested = Signal(str, str)
    ptz_open_requested = Signal(str)
    power_requested = Signal(str, bool)
    toast_requested = Signal(str)
    playback_state_changed = Signal(str)
    sd_pause_requested = Signal(str, bool)
    volume_changed = Signal(str, int)
    loading_progress_changed = Signal(str, int)
    _record_stopped = Signal(object, bool, str)

    def __init__(
        self,
        cam: Dict[str, Any],
        fit_mode: str = "fill",
        immersive: bool = False,
        start_paused: bool = False,
        volume: int = 100,
        sharp_scaling: bool = False,
        parent: Optional[QWidget] = None,
    ) -> None:
        super().__init__(parent)
        self.cam = cam
        self.stream_id: str = cam["stream_id"]
        self.fit_mode: str = fit_mode
        self.sharp_scaling: bool = bool(sharp_scaling)
        self.player: Optional[MpvPlayer] = None
        self.gl_surface: Optional[Any] = None
        self.win_surface: Optional[QWidget] = None
        self.muted: bool = True
        self.volume: int = max(0, min(100, int(volume)))
        self._last_nonzero_volume: int = self.volume if self.volume > 0 else 80
        self.recording: bool = False
        self.rec_path: Optional[Path] = None
        self.rec_started_at: float = 0.0
        self._rec_last_sec: int = -1
        self._recorder: Optional[backend.Go2RTCStreamRecorder] = None
        self.retry_count: int = 0
        self._connect_started_at: float = 0.0
        self._first_frame_at: float = 0.0
        self._last_progress_at: float = 0.0
        self._last_frame_sig: str = ""
        self._last_hb_frame: Optional[int] = None
        self._stats_dirty: bool = True
        self._last_badge_sig: str = ""
        self.state: TileState = TileState.PAUSED if start_paused else TileState.CREATED
        self._state_gen: int = 0
        self.gesture: GestureState = GestureState.IDLE
        self._hovered: bool = False
        self._is_primary: bool = False
        self.zoom_level: float = 0.0
        self.pan_x: float = 0.0
        self.pan_y: float = 0.0
        self._video_w: float = 0.0
        self._video_h: float = 0.0
        self._pan_drag_pos: Optional[Any] = None
        self._mpv_paused: bool = False
        self._sd_playback_mode: bool = False
        self._sd_speed: int = 1
        self._playback_url: Optional[str] = None
        self._live_recovering = False
        self._loading_pct: int = 0
        self._loading_stage_text: str = ""
        self._phase_started_at: float = 0.0
        self._loading_active: bool = False

        self.setObjectName("tile")
        self.setMinimumSize(160, 110)
        self.setSizePolicy(QSizePolicyType.Expanding, QSizePolicyType.Expanding)

        outer = QVBoxLayout(self)
        outer.setContentsMargins(0, 0, 0, 0)
        outer.setSpacing(0)

        # --- Full-bleed native video canvas ---
        self.video_holder = QWidget(self)
        self.video_holder.setStyleSheet("background-color:#000000;")
        self.video_holder.setSizePolicy(QSizePolicyType.Expanding, QSizePolicyType.Expanding)
        self.video_holder_layout = QVBoxLayout(self.video_holder)
        self.video_holder_layout.setContentsMargins(0, 0, 0, 0)
        self.video_holder_layout.setSpacing(0)

        if IS_MAC and MpvGLSurface is not None:
            # Lazily allocate libmpv + QOpenGLWidget when playing so standby tiles use zero RAM/threads on macOS.
            if not start_paused:
                self._ensure_mac_gl_player()
        else:
            self.win_surface = QWidget(self.video_holder)
            self.win_surface.setAttribute(Qt.WidgetAttribute.WA_NativeWindow, True)
            self.win_surface.setAttribute(Qt.WidgetAttribute.WA_DontCreateNativeAncestors, True)
            self.win_surface.setAttribute(Qt.WidgetAttribute.WA_OpaquePaintEvent, True)
            self.win_surface.setAttribute(Qt.WidgetAttribute.WA_NoSystemBackground, True)
            self.win_surface.setStyleSheet("background-color:#000000;")
            self.win_surface.setSizePolicy(QSizePolicyType.Expanding, QSizePolicyType.Expanding)
            self.win_surface.installEventFilter(self)
            self.video_holder_layout.addWidget(self.win_surface)

        # --- Minimalist Monochrome Standby Overlay (shown in TileState.PAUSED; hides native HWND so 100% crisp on Win32) ---
        self._standby_overlay = _SolidOverlayWidget(self.video_holder)
        self._standby_overlay.setCursor(Qt.CursorShape.PointingHandCursor)
        self._standby_overlay.setSizePolicy(QSizePolicyType.Expanding, QSizePolicyType.Expanding)
        sol = QVBoxLayout(self._standby_overlay)
        sol.setAlignment(Qt.AlignmentFlag.AlignCenter)
        sol.setSpacing(8)

        self._standby_play_btn = QPushButton()
        self._standby_play_btn._allow_drag_reorder = True  # type: ignore[attr-defined]
        self._standby_play_btn.setFixedSize(48, 48)
        self._standby_play_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self._standby_play_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self._standby_play_btn.setIcon(make_vec_icon("play", tc("ink"), 18))
        self._standby_play_btn.setIconSize(QSize(18, 18))
        self._standby_play_btn.clicked.connect(self.play_stream)
        sol.addWidget(self._standby_play_btn, alignment=Qt.AlignmentFlag.AlignCenter)

        self._standby_name = QLabel(cam.get("name", self.stream_id))
        self._standby_name.setAlignment(Qt.AlignmentFlag.AlignCenter)
        sol.addWidget(self._standby_name)

        self._standby_sub = QLabel("已待机 · 点击播放")
        self._standby_sub.setAlignment(Qt.AlignmentFlag.AlignCenter)
        sol.addWidget(self._standby_sub)

        self._standby_overlay.mousePressEvent = (
            lambda ev: self.play_stream()
            if ev.button() == Qt.MouseButton.LeftButton
            else (self._open_more_menu() if ev.button() == Qt.MouseButton.RightButton else None)
        )
        self._standby_overlay.setVisible(False)
        self.video_holder_layout.addWidget(self._standby_overlay)
        self._apply_standby_style()

        # --- Percentage Loading Overlay (child of video_holder, sits above win_surface without shrinking its HWND!) ---
        # Uses _SolidOverlayWidget (NEVER WA_OpaquePaintEvent!) so every percentage update & resize cleanly clears background.
        self._loading_overlay = _SolidOverlayWidget(self.video_holder)
        if IS_WIN:
            self._loading_overlay.setAttribute(Qt.WidgetAttribute.WA_NativeWindow, True)
            self._loading_overlay.setAttribute(Qt.WidgetAttribute.WA_DontCreateNativeAncestors, True)
        self._loading_overlay.setVisible(False)
        self._loading_overlay.installEventFilter(self)
        self.video_holder.installEventFilter(self)

        lol = QVBoxLayout(self._loading_overlay)
        lol.setAlignment(Qt.AlignmentFlag.AlignCenter)
        lol.setContentsMargins(18, 12, 18, 12)
        lol.setSpacing(6)

        self._loading_pct_lbl = QLabel("0%")
        self._loading_pct_lbl.setAlignment(Qt.AlignmentFlag.AlignCenter)
        lol.addWidget(self._loading_pct_lbl)

        self._loading_bar = QProgressBar(self._loading_overlay)
        self._loading_bar.setRange(0, 100)
        self._loading_bar.setValue(0)
        self._loading_bar.setTextVisible(False)
        self._loading_bar.setFixedSize(152, 4)
        lol.addWidget(self._loading_bar, alignment=Qt.AlignmentFlag.AlignCenter)

        self._loading_name_lbl = QLabel(cam.get("name", self.stream_id))
        self._loading_name_lbl.setAlignment(Qt.AlignmentFlag.AlignCenter)
        lol.addWidget(self._loading_name_lbl)

        self._loading_stage_lbl = QLabel("正在连接…")
        self._loading_stage_lbl.setAlignment(Qt.AlignmentFlag.AlignCenter)
        lol.addWidget(self._loading_stage_lbl)
        self._apply_loading_style()

        outer.addWidget(self.video_holder, stretch=1)

        # --- Crisp 28px Designeer hardware bottom strip (actions reveal cleanly on hover!) ---
        self.tile_bar = QWidget(self)
        self.tile_bar.setObjectName("tileBar")
        self.tile_bar.setFixedHeight(28)
        self.tile_bar.mousePressEvent = lambda ev: self._open_more_menu() if ev.button() == Qt.MouseButton.RightButton else None
        self.tile_bar.mouseDoubleClickEvent = lambda _ev: self._on_surface_dblclick()
        bl = QHBoxLayout(self.tile_bar)
        bl.setContentsMargins(10, 0, 9, 0)
        bl.setSpacing(6)

        self.online_dot = QLabel("●")
        self.online_dot.setStyleSheet(f"color:{tc('online_dot') if cam.get('online', True) else tc('offline_dot')};font-size:8px;background:transparent;")
        bl.addWidget(self.online_dot)

        self.main_tag = QLabel("主屏")
        self.main_tag.setStyleSheet(
            f"background:{tc('badge_bg')};color:{tc('badge_fg')};border:1px solid {tc('badge_border')};"
            "border-radius:4px;padding:0px 5px;font-size:9px;font-weight:700;"
        )
        self.main_tag.setVisible(False)
        bl.addWidget(self.main_tag)

        self.name_lbl = QLabel(cam.get("name", self.stream_id))
        self.name_lbl.setMinimumWidth(0)
        self.name_lbl.setSizePolicy(QSizePolicyType.Ignored, QSizePolicyType.Preferred)
        self.name_lbl.setStyleSheet(f"font-weight:500;font-size:11.5px;color:{tc('ink')};background:transparent;")
        self.name_lbl.setToolTip(cam.get("name", self.stream_id))
        bl.addWidget(self.name_lbl, stretch=1)

        self.status_lbl = QLabel("连接中")
        self.status_lbl.setSizePolicy(QSizePolicyType.Fixed, QSizePolicyType.Preferred)
        self.status_lbl.setStyleSheet(f"color:{tc('ink3')};font-size:10px;background:transparent;")
        bl.addWidget(self.status_lbl)

        self.zoom_btn = QPushButton("1.0×")
        self.zoom_btn.setProperty("tileBtn", True)
        self.zoom_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.zoom_btn.setStyleSheet(
            f"background:{tc('badge_bg')};color:{tc('badge_fg')};border:1px solid {tc('badge_border')};"
            f"border-radius:4px;padding:0px 5px;font-size:9.5px;font-weight:600;font-family:{_MONO_FONT};"
        )
        self.zoom_btn.setToolTip("当前画面缩放倍率（点击还原 1.0×，Ctrl+滚轮缩放，放大后可拖动）")
        self.zoom_btn.setVisible(False)
        self.zoom_btn.clicked.connect(self.reset_zoom)
        bl.addWidget(self.zoom_btn)

        self.hover_actions = QWidget(self.tile_bar)
        self.hover_actions.setObjectName("transparentHost")
        self.hover_actions.setStyleSheet("QWidget#transparentHost { background: transparent; }")
        hl = QHBoxLayout(self.hover_actions)
        hl.setContentsMargins(2, 0, 2, 0)
        hl.setSpacing(3)

        def _icon_tile_btn(icon_name: str, tip: str, slot: Any) -> QPushButton:
            b = QPushButton()
            b.setIcon(make_vec_icon(icon_name, tc("icon"), 13))
            b.setIconSize(QSize(13, 13))
            b.setFixedSize(24, 20)
            b.setFocusPolicy(Qt.FocusPolicy.NoFocus)
            b.setProperty("tileBtn", True)
            b.setToolTip(tip)
            b.clicked.connect(lambda _=False, fn=slot: fn())
            return b

        self.play_pause_btn = _icon_tile_btn(
            "play" if start_paused else "pause",
            "播放 / 待机",
            self.toggle_stream_pause,
        )
        hl.addWidget(self.play_pause_btn)

        self.mute_btn = _icon_tile_btn("volume-off", "静音 / 取消静音（快捷键 M，滚轮调音量）", self.toggle_mute)
        self.mute_btn.installEventFilter(self)
        hl.addWidget(self.mute_btn)

        # Compact inline volume cluster (revealed when unmuted): [−] [slider] [+] [80%]
        self.vol_cluster = QWidget(self.hover_actions)
        self.vol_cluster.setObjectName("transparentHost")
        self.vol_cluster.setStyleSheet("QWidget#transparentHost { background: transparent; }")
        vcl = QHBoxLayout(self.vol_cluster)
        vcl.setContentsMargins(0, 0, 0, 0)
        vcl.setSpacing(2)

        def _vol_step_btn(txt: str, tip: str, delta: int) -> QPushButton:
            b = QPushButton(txt, self.vol_cluster)
            b.setFixedSize(17, 18)
            b.setFocusPolicy(Qt.FocusPolicy.NoFocus)
            b.setProperty("tileBtn", True)
            b.setToolTip(tip)
            b.setAutoRepeat(True)
            b.setAutoRepeatDelay(350)
            b.setAutoRepeatInterval(70)
            b.setStyleSheet(
                f"font-size:12px;font-weight:700;padding:0px;border-radius:4px;color:{tc('icon')};"
            )
            b.clicked.connect(lambda _=False, d=delta: self.adjust_volume(d))
            b.installEventFilter(self)
            return b

        self.vol_down_btn = _vol_step_btn("−", "减小音量 5%（快捷键 ↓）", -5)
        vcl.addWidget(self.vol_down_btn)

        self.vol_slider = QSlider(Qt.Orientation.Horizontal, self.vol_cluster)
        self.vol_slider.setProperty("tileVol", True)
        self.vol_slider.setRange(0, 100)
        self.vol_slider.setValue(self.volume)
        self.vol_slider.setFixedWidth(44)
        self.vol_slider.setFixedHeight(18)
        self.vol_slider.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.vol_slider.setToolTip(f"音量 {self.volume}%（快捷键 ↑/↓）")
        self.vol_slider.setVisible(not self.muted)
        self.vol_slider.valueChanged.connect(self._on_vol_slider_changed)
        self.vol_slider.installEventFilter(self)
        vcl.addWidget(self.vol_slider)

        self.vol_up_btn = _vol_step_btn("+", "增大音量 5%（快捷键 ↑）", 5)
        vcl.addWidget(self.vol_up_btn)

        self.vol_val_lbl = QLabel(f"{self.volume}%", self.vol_cluster)
        self.vol_val_lbl.setFixedWidth(34)
        self.vol_val_lbl.setAlignment(Qt.AlignmentFlag.AlignRight | Qt.AlignmentFlag.AlignVCenter)
        self.vol_val_lbl.setStyleSheet(
            f"color:{tc('ink2')};font-size:10px;font-weight:600;font-family:{_MONO_FONT};background:transparent;"
        )
        self.vol_val_lbl.installEventFilter(self)
        vcl.addWidget(self.vol_val_lbl)

        self.vol_cluster.setFixedWidth(118)
        self.vol_cluster.setVisible(not self.muted)
        self.vol_cluster.installEventFilter(self)
        hl.addWidget(self.vol_cluster)

        self.pb_btn = _icon_tile_btn("history", "回看", lambda: self.playback_requested.emit(self.stream_id))
        hl.addWidget(self.pb_btn)

        self.ptz_btn = _icon_tile_btn("ptz", "云台摇杆", self._open_ptz)
        self.ptz_btn.setVisible(bool(cam.get("ptz", True)))
        hl.addWidget(self.ptz_btn)

        self.snap_btn = _icon_tile_btn("camera", "截图", self.take_snapshot)
        hl.addWidget(self.snap_btn)

        self.rec_btn = _icon_tile_btn("record", "开始 / 停止录像", self.toggle_record)
        hl.addWidget(self.rec_btn)

        self.more_btn = _icon_tile_btn("more", "更多（设为主屏 / 清晰度 / 云台 / 重连 / 移出）", self._open_more_menu)
        hl.addWidget(self.more_btn)

        self.hover_actions.setVisible(False)
        bl.addWidget(self.hover_actions)

        outer.addWidget(self.tile_bar)
        self.set_immersive(immersive)

        self.poll_timer = QTimer(self)
        self.poll_timer.setInterval(250)
        self.poll_timer.timeout.connect(self._poll_mpv)

        self.stats_timer = QTimer(self)
        self.stats_timer.setInterval(2000)
        self.stats_timer.timeout.connect(self._refresh_stats)

        self.retry_timer = QTimer(self)
        self.retry_timer.setSingleShot(True)
        self.retry_timer.timeout.connect(self.reconnect)

        self._record_stopped.connect(self._on_async_record_stopped)

        if start_paused:
            self._show_standby(True)
            self._set_status("已待机", tc("ink3"))
        else:
            init_gen = self._state_gen
            QTimer.singleShot(100, lambda g=init_gen: self._guarded_start(g))

    @property
    def _destroyed(self) -> bool:
        return self.state == TileState.DESTROYED

    def _ensure_mac_gl_player(self) -> bool:
        if not (IS_MAC and MpvGLSurface is not None):
            return False
        if self.player is not None and self.gl_surface is not None:
            return True
        try:
            self.player = MpvPlayer(
                backend.BIN_DIR,
                use_opengl_render=True,
                fit_mode=self.fit_mode,
                sharp_scaling=self.sharp_scaling,
            )
            self.player.set_volume(self.volume)
            self.player.set_mute(self.muted)
            self.gl_surface = MpvGLSurface(self.player, self.video_holder)
            self.gl_surface.double_clicked.connect(self._on_surface_dblclick)
            self.gl_surface.gl_error.connect(lambda e: self._set_status(f"GL错误: {e}", "#fca5a5"))
            self.gl_surface.installEventFilter(self)
            self.video_holder_layout.insertWidget(0, self.gl_surface)
            return True
        except Exception as exc:
            self._set_status(f"libmpv 失败: {exc}", "#fca5a5")
            return False

    def _transition_state(self, new_state: TileState, bump_gen: bool = False) -> int:
        if self.state == TileState.DESTROYED:
            return self._state_gen
        self.state = new_state
        if bump_gen:
            self._state_gen += 1
        return self._state_gen

    def _guarded_start(self, gen: int) -> None:
        if gen == self._state_gen and self.state not in (TileState.DESTROYED, TileState.PAUSED):
            self.start_playback()

    def _sync_tile_bar(self) -> None:
        show_actions = bool(self._hovered or self.recording)
        self.hover_actions.setVisible(show_actions)
        self.status_lbl.setVisible(not show_actions and not self._loading_active)

    def flash_focus(self) -> None:
        """Crisp 180ms focus-ring feedback on tile promotion (zero D3D11 SwapChain overhead)."""
        self.setProperty("flash", True)
        self.style().unpolish(self)
        self.style().polish(self)

        def _clear() -> None:
            if self.state != TileState.DESTROYED:
                self.setProperty("flash", False)
                self.style().unpolish(self)
                self.style().polish(self)

        QTimer.singleShot(180, _clear)

    def _on_surface_dblclick(self) -> None:
        if self.zoom_level > 0.01:
            self.reset_zoom()
            return
        self.maximize_requested.emit(self.stream_id)

    def _active_video_surface(self) -> QWidget:
        return self.gl_surface or self.win_surface or self.video_holder

    def _get_cached_video_dims(self) -> tuple[float, float]:
        if self._video_w > 0.0 and self._video_h > 0.0:
            return self._video_w, self._video_h
        if self.player:
            try:
                dw = float(self.player.get_property("dwidth") or self.player.get_property("width") or 0)
                dh = float(self.player.get_property("dheight") or self.player.get_property("height") or 0)
                if dw > 0.0 and dh > 0.0:
                    self._video_w, self._video_h = dw, dh
            except Exception:
                pass
        return self._video_w, self._video_h

    def adjust_zoom(
        self,
        angle_delta: int,
        anchor_local: Optional[Any] = None,
        anchor_global: Optional[Any] = None,
    ) -> None:
        if not self.player or angle_delta == 0:
            return
        # Scale proportionally to wheel delta so high-res trackpads glide smoothly while standard 120-unit notches step 0.18.
        raw_step = (float(angle_delta) / 120.0) * 0.18
        if raw_step > 0:
            step = max(0.03, min(0.28, raw_step))
        else:
            step = min(-0.03, max(-0.28, raw_step))
        old_z = self.zoom_level
        new_z = max(0.0, min(3.0, old_z + step))
        if new_z <= 0.02:
            self.reset_zoom()
            return
        surf = self._active_video_surface()
        w = max(1, surf.width())
        h = max(1, surf.height())
        cx: Optional[float] = None
        cy: Optional[float] = None
        if anchor_local is not None:
            cx, cy = float(anchor_local.x()), float(anchor_local.y())
        elif anchor_global is not None:
            try:
                lp = surf.mapFromGlobal(anchor_global)
            except TypeError:
                lp = surf.mapFromGlobal(anchor_global.toPoint())
            cx, cy = float(lp.x()), float(lp.y())
        vid_w, vid_h = self._get_cached_video_dims()
        self.pan_x, self.pan_y = compute_cursor_zoom_pan(
            old_z, new_z, self.pan_x, self.pan_y,
            cx, cy, w, h, vid_w, vid_h, self.fit_mode,
        )
        self.zoom_level = new_z
        scale = 2.0 ** self.zoom_level
        self.player.set_zoom(self.zoom_level)
        self.player.set_pan(self.pan_x, self.pan_y)
        self.zoom_btn.setText(f"{scale:.1f}×")
        self.zoom_btn.setVisible(True)
        if old_z <= 0.01:
            self.toast_requested.emit(f"{self.cam.get('name', self.stream_id)} · 缩放 {scale:.1f}×（拖动平移 · 双击还原）")

    def reset_zoom(self) -> None:
        self.zoom_level = 0.0
        self.pan_x = 0.0
        self.pan_y = 0.0
        if self.player:
            self.player.reset_zoom()
        self.zoom_btn.setVisible(False)
        self.zoom_btn.setText("1.0×")

    def eventFilter(self, obj: Any, event: Any) -> bool:
        if obj is not None and obj in (
            getattr(self, "mute_btn", None),
            getattr(self, "vol_cluster", None),
            getattr(self, "vol_down_btn", None),
            getattr(self, "vol_slider", None),
            getattr(self, "vol_up_btn", None),
            getattr(self, "vol_val_lbl", None),
        ):
            if event.type() == QEventType.Wheel and not _is_zoom_modifier(event.modifiers()):
                delta = event.angleDelta().y() or event.angleDelta().x()
                if delta != 0:
                    self.adjust_volume(5 if delta > 0 else -5)
                    event.accept()
                    return True
            return False
        if obj is self.video_holder and event.type() == QEventType.Resize:
            if self._loading_overlay is not None:
                self._loading_overlay.setGeometry(self.video_holder.rect())
                if self._loading_overlay.isVisible():
                    self._loading_overlay.raise_()
                    self._loading_overlay.update()
            return False
        if obj is self._loading_overlay:
            et = event.type()
            if et == QEventType.MouseButtonPress and event.button() == Qt.MouseButton.RightButton:
                self._open_more_menu()
                return True
            if et == QEventType.MouseButtonDblClick and event.button() == Qt.MouseButton.LeftButton:
                self._on_surface_dblclick()
                return True
            return False
        if obj in (self.win_surface, self.gl_surface):
            et = event.type()
            if et == QEventType.Wheel:
                if _is_zoom_modifier(event.modifiers()):
                    delta = event.angleDelta().y() or event.angleDelta().x()
                    self.adjust_zoom(int(delta), anchor_local=event_pos(event))
                    event.accept()
                    return True
            elif et == QEventType.MouseButtonPress and event.button() == Qt.MouseButton.RightButton:
                self._open_more_menu()
                return True
            elif et == QEventType.MouseButtonPress and event.button() == Qt.MouseButton.LeftButton:
                self._pan_drag_pos = event_pos(event)
                self.gesture = GestureState.PRESSED
                return False
            elif et == QEventType.MouseMove and (event.buttons() & Qt.MouseButton.LeftButton):
                if self.gesture in (GestureState.PRESSED, GestureState.PANNING) and self._pan_drag_pos is not None and self.zoom_level > 0.01 and self.player:
                    dp = event_pos(event) - self._pan_drag_pos
                    if abs(dp.x()) > 2 or abs(dp.y()) > 2:
                        self.gesture = GestureState.PANNING
                    self._pan_drag_pos = event_pos(event)
                    w = max(1, obj.width())
                    h = max(1, obj.height())
                    vid_w, vid_h = self._get_cached_video_dims()
                    vw, vh = _video_display_size(w, h, vid_w, vid_h, self.fit_mode)
                    scale = 2.0 ** self.zoom_level
                    max_px = max(0.0, (scale * vw - w) / (2.0 * scale * vw))
                    max_py = max(0.0, (scale * vh - h) / (2.0 * scale * vh))
                    self.pan_x = max(-max_px, min(max_px, self.pan_x + dp.x() / (vw * scale)))
                    self.pan_y = max(-max_py, min(max_py, self.pan_y + dp.y() / (vh * scale)))
                    self.player.set_pan(self.pan_x, self.pan_y)
                    return True
            elif et == QEventType.MouseButtonRelease and event.button() == Qt.MouseButton.LeftButton:
                self.gesture = GestureState.IDLE
                self._pan_drag_pos = None
                return False
            elif et == QEventType.MouseButtonDblClick and event.button() == Qt.MouseButton.LeftButton:
                self.gesture = GestureState.IDLE
                self._pan_drag_pos = None
                self._on_surface_dblclick()
                return True
        return super().eventFilter(obj, event)

    def _apply_standby_style(self) -> None:
        is_dark = CURRENT_THEME == "dark"
        bg = tc("page")
        btn_bg = "#25262b" if is_dark else "#ffffff"
        btn_bd = "#383b45" if is_dark else "#dfdfd9"
        btn_hov = "#30323a" if is_dark else "#fafaf8"
        self._standby_overlay.set_bg_hex(bg, fluted=True)
        self._standby_play_btn.setStyleSheet(
            f"QPushButton{{background:{btn_bg};border:1px solid {btn_bd};border-radius:24px;padding:0px;}}"
            f"QPushButton:hover{{background:{btn_hov};border-color:{tc('accent')};}}"
        )
        self._standby_play_btn.setIcon(make_vec_icon("play", tc("icon"), 18))
        self._standby_name.setStyleSheet(f"color:{tc('ink')};font-size:13px;font-weight:600;background:transparent;")
        self._standby_sub.setStyleSheet(f"color:{tc('ink3')};font-size:11px;background:transparent;")

    def _apply_loading_style(self) -> None:
        is_dark = CURRENT_THEME == "dark"
        bg = tc("page")
        track = "#2a2c34" if is_dark else "#e2e2de"
        chunk = "#e5a93c" if self._sd_playback_mode else tc("accent")
        self._loading_overlay.set_bg_hex(bg, fluted=True)
        self._loading_pct_lbl.setStyleSheet(
            f"color:{tc('ink')};font-size:24px;font-weight:700;background:transparent;"
            f"font-family:{_MONO_FONT};"
        )
        self._loading_bar.setStyleSheet(
            f"QProgressBar{{background:{track};border:none;border-radius:2px;}}"
            f"QProgressBar::chunk{{background:{chunk};border-radius:2px;}}"
        )
        self._loading_name_lbl.setStyleSheet(f"color:{tc('ink')};font-size:12.5px;font-weight:600;background:transparent;")
        self._loading_stage_lbl.setStyleSheet(f"color:{tc('ink3')};font-size:10.5px;background:transparent;")

    def _set_loading_progress(
        self,
        pct: int,
        stage_text: str,
        *,
        visible: bool = True,
        monotonic: bool = True,
        status_color: str = "",
    ) -> None:
        clamped = max(0, min(100, int(pct)))
        if monotonic and self._loading_active and clamped < self._loading_pct:
            clamped = self._loading_pct
        self._loading_pct = clamped
        self._loading_stage_text = stage_text
        self._loading_pct_lbl.setText(f"{clamped}%")
        self._loading_bar.setValue(clamped)
        self._loading_stage_lbl.setText(stage_text)
        if visible:
            self._loading_active = True
            self._sync_tile_bar()
            self._loading_overlay.setGeometry(self.video_holder.rect())
            if not self._loading_overlay.isVisible():
                self._loading_overlay.show()
            self._loading_overlay.raise_()
            self._loading_overlay.update()
        else:
            prefix = "回看载入" if (self._sd_playback_mode or self._playback_url) else "载入"
            self._set_status(f"{prefix} {clamped}%", status_color or "#fbbf24")
        self.loading_progress_changed.emit(self.stream_id, clamped)

    def _hide_loading_overlay(self) -> None:
        self._loading_active = False
        self._loading_overlay.hide()
        self._sync_tile_bar()

    def _tick_loading_progress(self) -> None:
        if self.state not in (TileState.WAITING_HWND, TileState.CONNECTING, TileState.WAITING_FRAME):
            return
        now = time.time()
        elapsed = max(0.0, now - (self._phase_started_at or self._connect_started_at or now))
        is_sd = bool(self._sd_playback_mode or self._playback_url)
        if self.state == TileState.WAITING_HWND:
            pct = 12
            stage = "加载中…"
        elif self.state == TileState.CONNECTING:
            pct = int(18 + 40 * (1.0 - math.exp(-elapsed / 1.8)))
            pct = min(58, pct)
            if is_sd:
                stage = "加载回看…"
            elif elapsed < 1.2:
                stage = "连接中…"
            else:
                stage = "加载画面…"
        else:
            base = max(66, self._loading_pct)
            pct = int(base + (95 - base) * (1.0 - math.exp(-elapsed / 0.75)))
            pct = min(95, pct)
            stage = "加载回看…" if is_sd else "加载画面…"
        self._set_loading_progress(pct, stage, visible=True, monotonic=True)

    def _show_standby(self, paused: bool) -> None:
        if paused:
            self._hide_loading_overlay()
        self._standby_overlay.setVisible(paused)
        if self.gl_surface is not None:
            self.gl_surface.setVisible(not paused)
        if self.win_surface is not None:
            self.win_surface.setVisible(not paused)
        self.play_pause_btn.setIcon(make_vec_icon("play" if paused else "pause", tc("icon"), 13))
        self.play_pause_btn.setToolTip("播放" if paused else "待机")

    def is_paused(self) -> bool:
        return self.state == TileState.PAUSED

    def play_stream(self) -> None:
        if self.state == TileState.DESTROYED:
            return
        if self.state != TileState.PAUSED and self.state != TileState.CREATED:
            if self._mpv_paused:
                self.set_mpv_paused(False)
            return
        self._mpv_paused = False
        self._show_standby(False)
        self._transition_state(TileState.CREATED, bump_gen=True)
        self.start_playback()
        self.playback_state_changed.emit(self.stream_id)

    def pause_stream(self) -> None:
        if self.state in (TileState.DESTROYED, TileState.PAUSED):
            return
        self._transition_state(TileState.PAUSED, bump_gen=True)
        self.retry_timer.stop()
        self.poll_timer.stop()
        self.stats_timer.stop()
        if self.recording:
            rec = self._recorder
            rec_path = self.rec_path
            self._recorder = None
            self._reset_record_ui()
            self._stop_recorder_async(rec, rec_path)
        self._mpv_paused = False
        self._sd_playback_mode = False
        self._sd_speed = 1
        self._playback_url = None
        self._live_recovering = False
        self._first_frame_at = 0.0
        self._last_frame_sig = ""
        if self.player:
            try:
                self.player.set_property("pause", "no")
                self.player.stop()
            except Exception:
                pass
        self._show_standby(True)
        self._sync_tile_bar()
        self._set_status("已待机", tc("ink3"))
        self.playback_state_changed.emit(self.stream_id)

    def toggle_stream_pause(self) -> None:
        if self._sd_playback_mode and not self.is_paused():
            self.sd_pause_requested.emit(self.stream_id, not self._mpv_paused)
        elif self.state == TileState.PAUSED:
            self.play_stream()
        else:
            self.pause_stream()

    def set_mpv_paused(self, paused: bool) -> None:
        self._mpv_paused = bool(paused)
        if self.player and self.state != TileState.DESTROYED:
            try:
                self.player.set_property("pause", "yes" if paused else "no")
            except Exception:
                pass
        if not paused:
            self._last_progress_at = time.time()
        self.play_pause_btn.setIcon(make_vec_icon("play" if paused else "pause", tc("icon"), 13))
        self.playback_state_changed.emit(self.stream_id)

    def set_sd_playback_badge(self, active: bool, speed: int = 1) -> None:
        self._sd_playback_mode = bool(active)
        self._sd_speed = int(speed) if speed in PLAYBACK_SPEEDS else 1
        self._apply_loading_style()
        if active:
            if not self._loading_active:
                badge_txt = f"回看 {self._sd_speed}×" if self._sd_speed > 1 else "回看"
                self.status_lbl.setText(badge_txt)
                self.status_lbl.setStyleSheet(
                    "background:#e86b24;color:#ffffff;border:1px solid #f07b38;"
                    f"border-radius:4px;padding:0px 5px;font-size:9.5px;font-weight:700;font-family:{_MONO_FONT};"
                )
            self.status_lbl.setToolTip(f"正在回看 ({self._sd_speed}×)")
        elif self.state == TileState.PLAYING:
            self._refresh_stats()

    def refresh_theme(self) -> None:
        if self.state == TileState.DESTROYED:
            return
        self._apply_standby_style()
        self._apply_loading_style()
        self.online_dot.setStyleSheet(
            f"color:{tc('online_dot') if self.cam.get('online', True) else tc('offline_dot')};font-size:8px;background:transparent;"
        )
        self.main_tag.setStyleSheet(
            f"background:{tc('badge_bg')};color:{tc('badge_fg')};border:1px solid {tc('badge_border')};"
            "border-radius:4px;padding:0px 5px;font-size:8.5px;font-weight:700;letter-spacing:0.3px;"
            f"font-family:{_MONO_FONT};"
        )
        self.name_lbl.setStyleSheet(f"font-weight:500;font-size:11.5px;color:{tc('ink')};background:transparent;")
        self.zoom_btn.setStyleSheet(
            f"background:{tc('badge_bg')};color:{tc('badge_fg')};border:1px solid {tc('badge_border')};"
            "border-radius:4px;padding:0px 5px;font-size:9.5px;font-weight:600;"
            f"font-family:{_MONO_FONT};"
        )
        ic = tc("icon")
        self.play_pause_btn.setIcon(make_vec_icon("play" if self.state == TileState.PAUSED or self._mpv_paused else "pause", ic, 13))
        self.mute_btn.setIcon(make_vec_icon("volume-off" if self.muted else "volume-on", ic if self.muted else tc("status_ok"), 13))
        for b in (self.vol_down_btn, self.vol_up_btn):
            b.setStyleSheet(f"font-size:12px;font-weight:700;padding:0px;border-radius:4px;color:{ic};")
        self.vol_val_lbl.setStyleSheet(
            f"color:{tc('ink2')};font-size:10px;font-weight:600;font-family:{_MONO_FONT};background:transparent;"
        )
        self.pb_btn.setIcon(make_vec_icon("history", ic, 13))
        self.ptz_btn.setIcon(make_vec_icon("ptz", ic, 13))
        self.snap_btn.setIcon(make_vec_icon("camera", ic, 13))
        if not self.recording:
            self.rec_btn.setIcon(make_vec_icon("record", ic, 13))
        self.more_btn.setIcon(make_vec_icon("more", ic, 13))
        self._last_badge_sig = ""
        self._stats_dirty = True
        if self._sd_playback_mode:
            self.set_sd_playback_badge(True, self._sd_speed)
        elif self.state == TileState.PLAYING:
            self.status_lbl.setStyleSheet(
                f"background:{tc('live_badge_bg')};color:{tc('live_badge_fg')};border:1px solid {tc('live_badge_border')};"
                f"border-radius:4px;padding:0px 5px;font-size:9.5px;font-weight:600;font-family:{_MONO_FONT};"
            )
        else:
            self.status_lbl.setStyleSheet(f"color:{tc('ink3')};font-size:10px;background:transparent;")

    def _set_status(self, text: str, color: str = "") -> None:
        self._last_badge_sig = ""
        self.status_lbl.setText(text)
        col = color or tc("ink3")
        self.status_lbl.setStyleSheet(f"color:{col};font-size:10.5px;background:transparent;")

    def set_immersive(self, immersive: bool) -> None:
        self.tile_bar.setVisible(not immersive)

    def set_sharp_scaling(self, enabled: bool) -> None:
        self.sharp_scaling = bool(enabled)
        if self.player and hasattr(self.player, "set_sharp_scaling"):
            self.player.set_sharp_scaling(self.sharp_scaling)

    def set_fit_mode(self, mode: str) -> None:
        self.fit_mode = mode
        if self.player:
            self.player.set_fit_mode(mode)
            if self.zoom_level > 0.01:
                surf = self._active_video_surface()
                vid_w, vid_h = self._get_cached_video_dims()
                self.pan_x, self.pan_y = compute_cursor_zoom_pan(
                    self.zoom_level, self.zoom_level, self.pan_x, self.pan_y,
                    None, None, max(1, surf.width()), max(1, surf.height()),
                    vid_w, vid_h, self.fit_mode,
                )
                self.player.set_pan(self.pan_x, self.pan_y)

    def set_primary_ui(self, is_primary: bool, show_promote: bool) -> None:
        self._is_primary = bool(is_primary)
        self.setProperty("primary", is_primary)
        self.main_tag.setVisible(is_primary)
        self.style().unpolish(self)
        self.style().polish(self)

    def update_quality_badge(self, subtype: str) -> None:
        self.cam["subtype"] = subtype

    def start_playback(self) -> None:
        if self.state in (TileState.DESTROYED, TileState.PAUSED):
            return
        self.retry_timer.stop()

        if IS_MAC and MpvGLSurface is not None and self.player is None:
            self._ensure_mac_gl_player()

        if not IS_MAC and self.win_surface is not None:
            # Wait until tile is shown & laid out so Win32 HWND is realized (prevents standalone mpv window popup!)
            if not self.isVisible() or self.win_surface.width() < 20 or self.win_surface.height() < 20:
                gen = self._transition_state(TileState.WAITING_HWND, bump_gen=True)
                self._phase_started_at = time.time()
                self._set_loading_progress(10, "加载中…", visible=True, monotonic=False)
                QTimer.singleShot(30, lambda g=gen: self._guarded_start(g))
                return
            hwnd = int(self.win_surface.winId())
            if not hwnd:
                gen = self._transition_state(TileState.WAITING_HWND, bump_gen=True)
                self._phase_started_at = time.time()
                self._set_loading_progress(10, "加载中…", visible=True, monotonic=False)
                QTimer.singleShot(30, lambda g=gen: self._guarded_start(g))
                return
            if self.player is not None and self.player.wid != hwnd:
                self.player.destroy()
                self.player = None
            if self.player is None:
                self._set_loading_progress(12, "加载中…", visible=True, monotonic=False)
                try:
                    self.player = MpvPlayer(
                        backend.BIN_DIR,
                        wid=hwnd,
                        use_opengl_render=False,
                        fit_mode=self.fit_mode,
                        sharp_scaling=self.sharp_scaling,
                    )
                    self.player.set_volume(self.volume)
                    self.player.set_mute(self.muted)
                except Exception as exc:
                    self._transition_state(TileState.BACKOFF_RETRY, bump_gen=True)
                    self._set_loading_progress(0, f"播放器初始化失败：{exc}", visible=True, monotonic=False, status_color="#fca5a5")
                    self._set_status(f"播放器失败: {exc}", "#fca5a5")
                    return

        if not self.player:
            return

        gen = self._transition_state(TileState.CONNECTING, bump_gen=True)
        self.player.set_fit_mode(self.fit_mode)
        rtsp_url = self._playback_url or self.cam.get("rtsp_url") or f"rtsp://127.0.0.1:{backend.GO2RTC_RTSP_PORT}/{self.stream_id}"
        is_sd = bool(self._sd_playback_mode or self._playback_url)
        is_ff_sd = bool(is_sd and self._sd_speed >= 4)
        if IS_WIN:
            # Dedicated SD loads reset the demuxer and avoid retaining live D3D surfaces.
            self.player.set_property("hwdec", "auto-copy" if self._playback_url else "d3d11va,dxva2,auto-safe")
        # Low-latency probe + 1 decode thread eliminates frame-threading reorder delay (~150ms)
        # and extra GPU decoder surfaces on hardware-decoded streams.
        if is_ff_sd:
            self.player.set_property("demuxer-lavf-analyzeduration", "0.1")
            self.player.set_property("demuxer-lavf-probesize", "32768")
            self.player.set_property("vd-lavc-threads", "1")
            # Give fast-forward SD playback a small 350ms jitter buffer and disable
            # aggressive frame-drop latency hacks so Wi-Fi/P2P burst jitter glides smoothly.
            self.player.set_property("cache", "yes")
            self.player.set_property("cache-secs", "0.5")
            self.player.set_property("demuxer-readahead-secs", "0.35")
            self.player.set_property("video-latency-hacks", "no")
        elif is_sd:
            self.player.set_property("demuxer-lavf-analyzeduration", "0.25")
            self.player.set_property("demuxer-lavf-probesize", "131072")
            self.player.set_property("vd-lavc-threads", "1")
            self.player.set_property("cache", "no")
            self.player.set_property("demuxer-readahead-secs", "0.2")
            self.player.set_property("video-latency-hacks", "yes")
        else:
            self.player.set_property("demuxer-lavf-analyzeduration", "0.1")
            self.player.set_property("demuxer-lavf-probesize", "32768")
            self.player.set_property("vd-lavc-threads", "1")
            self.player.set_property("cache", "no")
            self.player.set_property("demuxer-readahead-secs", "0.2")
            self.player.set_property("video-latency-hacks", "yes")
        now = time.time()
        self._connect_started_at = now
        self._phase_started_at = now
        self._first_frame_at = 0.0
        self._last_progress_at = now
        self._last_frame_sig = ""
        self._last_hb_frame = None
        self._stats_dirty = True
        self._last_badge_sig = ""
        self._set_loading_progress(
            18,
            "加载回看…" if is_sd else "连接中…",
            visible=True,
            monotonic=False,
        )
        # Drain stale queued END_FILE/ERROR events from a previous connection before loadfile
        # so the new generation cannot misclassify them as an immediate disconnect.
        try:
            self.player.poll_events()
        except Exception:
            pass
        rc = self.player.play(rtsp_url)
        if rc < 0:
            self.retry_count += 1
            delay_ms = min(8000, 2500 + self.retry_count * 1000)
            self._transition_state(TileState.BACKOFF_RETRY)
            self._set_loading_progress(
                0,
                f"连接失败，{delay_ms // 1000} 秒后重连…",
                visible=True,
                monotonic=False,
                status_color="#f87171",
            )
            self._set_status(f"连接失败 {delay_ms // 1000}s重连", "#f87171")
            self.retry_timer.start(delay_ms)
            return
        # Poll rapidly (40ms) while connecting so first frame is shown immediately upon decode
        self.poll_timer.setInterval(40)
        if not self.poll_timer.isActive():
            self.poll_timer.start()
        if not self.stats_timer.isActive():
            self.stats_timer.start()
        if IS_WIN and self.win_surface is not None:
            hwnd = int(self.win_surface.winId())
            _make_win_surface_mouse_passthrough(hwnd)
            if self._loading_active and self._loading_overlay.isVisible():
                self._loading_overlay.raise_()
            QTimer.singleShot(350, lambda g=gen, h=hwnd: _make_win_surface_mouse_passthrough(h) if g == self._state_gen and self.state != TileState.DESTROYED else None)
            QTimer.singleShot(1200, lambda g=gen, h=hwnd: _make_win_surface_mouse_passthrough(h) if g == self._state_gen and self.state != TileState.DESTROYED else None)

    def ensure_hwnd_synced(self) -> None:
        if self.state in (TileState.DESTROYED, TileState.PAUSED) or IS_MAC or self.win_surface is None or self.player is None:
            return
        hwnd = int(self.win_surface.winId())
        if hwnd != self.player.wid:
            if self._sd_playback_mode:
                # Rebind player HWND without rewinding an active SD playback back to its initial URL
                # by requesting the host window to re-seek at the current SD playhead if available.
                win = self.window()
                cur_pos = getattr(win, "_sd_positions", {}).get(self.stream_id, 0) if win is not None else 0
                if cur_pos > 0 and hasattr(win, "_seek_sd_inline"):
                    self.start_playback()
                    win._seek_sd_inline(self.stream_id, int(cur_pos), max(1, int(self._sd_speed or 1)))
                    return
            self.start_playback()
        else:
            _make_win_surface_mouse_passthrough(hwnd)

    def reconnect(self) -> None:
        if self.state in (TileState.DESTROYED, TileState.PAUSED):
            return
        if self.zoom_level > 0.01:
            self.reset_zoom()
        self._set_status("重连中...", tc("status_warn"))
        self.start_playback()

    def prepare_sd_source(self) -> None:
        """Release the live consumer before opening a separate SD producer."""
        if self.state == TileState.DESTROYED:
            return
        self._transition_state(TileState.CREATED, bump_gen=True)
        self.retry_timer.stop()
        self.poll_timer.stop()
        self.stats_timer.stop()
        self._first_frame_at = 0.0
        self._connect_started_at = 0.0
        self._last_frame_sig = ""
        if self.player:
            self.player.stop()
            self.player.poll_events()
        self._show_standby(False)
        self._set_loading_progress(10, "正在定位回看录像…", visible=True, monotonic=False)

    def load_sd_source(self, url: str, speed: int) -> None:
        if self.state == TileState.DESTROYED:
            return
        self._playback_url = url
        self._mpv_paused = False
        self._transition_state(TileState.CREATED, bump_gen=True)
        self._show_standby(False)
        self.set_sd_playback_badge(True, speed)
        if self.player:
            self.player.set_property("pause", "no")
        self.start_playback()
        self.playback_state_changed.emit(self.stream_id)

    def restart_live_playback(self) -> None:
        """Keep the player/surface, but replace a producer that failed to resume live video."""
        if self.state in (TileState.DESTROYED, TileState.PAUSED):
            return
        gen = self._transition_state(TileState.CREATED, bump_gen=True)
        self._live_recovering = True
        self.retry_timer.stop()
        self.poll_timer.stop()
        self.stats_timer.stop()
        self._mpv_paused = False
        self._first_frame_at = 0.0
        self._last_frame_sig = ""
        if self.player:
            self.player.set_property("pause", "no")
            self.player.stop()
            self.player.poll_events()
        self._set_loading_progress(15, "正在切回实时画面…", visible=True, monotonic=False)
        # Let go2rtc release the camera session before attaching the live consumer.
        QTimer.singleShot(180, lambda g=gen: self._guarded_start(g))

    def pause_for_playback(self) -> None:
        """Temporarily release this camera's live RTSP consumer so SD playback gets uncontested CS2 slot."""
        if self.state == TileState.DESTROYED:
            return
        self._state_gen += 1
        self.retry_timer.stop()
        self.poll_timer.stop()
        self.stats_timer.stop()
        if self.player:
            self.player.stop()
        self._set_status("回看中…", tc("ink3"))

    def resume_after_playback(self) -> None:
        if self.state == TileState.DESTROYED:
            return
        self.start_playback()

    def _poll_mpv(self) -> None:
        if not self.player or self.state == TileState.DESTROYED:
            return
        for ev_id, err, reason in self.player.poll_events():
            if ev_id in (MPV_EVENT_FILE_LOADED, MPV_EVENT_VIDEO_RECONFIG, MPV_EVENT_PLAYBACK_RESTART):
                self._stats_dirty = True
                if self.state == TileState.CONNECTING:
                    self._transition_state(TileState.WAITING_FRAME)
                    self._phase_started_at = time.time()
                    is_sd = bool(self._sd_playback_mode or self._playback_url)
                    self._set_loading_progress(
                        max(66, self._loading_pct),
                        "加载回看…" if is_sd else "加载画面…",
                        visible=True,
                        monotonic=True,
                    )
                self._refresh_stats()
            elif ev_id == MPV_EVENT_END_FILE:
                if reason == MPV_END_FILE_REASON_STOP:
                    continue
                self._first_frame_at = 0.0
                self.retry_count += 1
                delay_ms = min(8000, 2500 + self.retry_count * 1000)
                self._transition_state(TileState.BACKOFF_RETRY)
                self.poll_timer.setInterval(250)
                if reason == MPV_END_FILE_REASON_ERROR and err:
                    self._set_loading_progress(
                        0,
                        f"连接中断，{delay_ms // 1000} 秒后重连…",
                        visible=True,
                        monotonic=False,
                        status_color="#f87171",
                    )
                    self._set_status(f"中断 {delay_ms // 1000}s重连", "#f87171")
                    if self._sd_playback_mode:
                        detail = getattr(self.player, "last_error", "") or self.player.error_string(err)
                        self.toast_requested.emit(f"回看失败：{detail}（正在重试）")
                else:
                    self._set_loading_progress(
                        0,
                        f"连接断开，{delay_ms // 1000} 秒后重连…",
                        visible=True,
                        monotonic=False,
                        status_color="#f87171",
                    )
                    self._set_status(f"断开 {delay_ms // 1000}s重连", "#f87171")
                self.retry_timer.start(delay_ms)

        if self.recording:
            self._update_record_clock()

        # While loading, check first-frame readiness every 100ms instead of waiting up to 2s for stats_timer
        if self.state in (TileState.CONNECTING, TileState.WAITING_FRAME):
            self._refresh_stats()
            if self.state in (TileState.CONNECTING, TileState.WAITING_FRAME):
                self._tick_loading_progress()

    def _update_record_clock(self) -> None:
        if not self.recording or self._destroyed:
            return
        if self._recorder is not None and self._recorder.done_ev.is_set():
            saved_ok, rec_err = self._stop_recorder()
            self._reset_record_ui()
            if saved_ok and self.rec_path and self.rec_path.exists():
                mb = self.rec_path.stat().st_size / (1024 * 1024)
                if rec_err:
                    self.toast_requested.emit(f"连接中断，录像已提前保存：{self.rec_path.name} ({mb:.2f} MB)")
                else:
                    self.toast_requested.emit(f"录像已保存：{self.rec_path.name} ({mb:.2f} MB)")
            elif rec_err:
                self.toast_requested.emit(f"录像异常中断：{rec_err}")
            else:
                self.toast_requested.emit("录像已中断，未录到有效画面")
            return
        sec = max(0, int(time.monotonic() - self.rec_started_at))
        if sec == self._rec_last_sec:
            return
        self._rec_last_sec = sec
        mm, ss = divmod(sec, 60)
        if mm >= 60:
            hh, mm = divmod(mm, 60)
            self.rec_btn.setFixedSize(70, 20)
            self.rec_btn.setText(f" {hh:02d}:{mm:02d}:{ss:02d}")
        else:
            self.rec_btn.setFixedSize(56, 20)
            self.rec_btn.setText(f" {mm:02d}:{ss:02d}")

    def _refresh_stats(self) -> None:
        if not self.player or self._destroyed or self.state == TileState.PAUSED:
            return
        now = time.time()
        if self._mpv_paused:
            self._last_progress_at = now
            return
        if self.recording:
            self._update_record_clock()

        # Steady-state ultra-low-overhead stall watchdog: 1 single int64 ctypes call instead of 7 string
        # property IPCs + full QSS re-parse every 2 seconds! Full metadata only re-reads on VIDEO_RECONFIG.
        if (
            self.state == TileState.PLAYING
            and not self._stats_dirty
            and self._first_frame_at
            and hasattr(self.player, "get_heartbeat_frame")
        ):
            hb = self.player.get_heartbeat_frame()
            if hb is not None:
                if hb != self._last_hb_frame:
                    self._last_hb_frame = hb
                    self._last_progress_at = now
                    if now - self._first_frame_at >= 10.0:
                        self.retry_count = 0
                elif now - self._last_progress_at > 20.0:
                    self._first_frame_at = 0.0
                    self.retry_count += 1
                    self._set_status("画面卡住，正在重连…", "#f87171")
                    self.reconnect()
                return

        use_light = self.state in (TileState.CONNECTING, TileState.WAITING_FRAME)
        st = self.player.get_readiness_stats() if use_light and hasattr(self.player, "get_readiness_stats") else None
        if not isinstance(st, dict):
            use_light = False
            st = self.player.get_stats() or {}
        w, h = st.get("width", ""), st.get("height", "")
        codec = st.get("codec", "")
        hwdec = st.get("hwdec", "")
        frame_sig = f"{st.get('frames', '')}|{st.get('time_pos', '')}"

        if w and h and w != "0" and frame_sig != "|":
            try:
                fw, fh = float(w), float(h)
                if fw > 0.0 and fh > 0.0:
                    self._video_w, self._video_h = fw, fh
            except ValueError:
                pass
            if frame_sig != self._last_frame_sig:
                self._last_frame_sig = frame_sig
                try:
                    self._last_hb_frame = int(st.get("frames")) if st.get("frames") else self._last_hb_frame
                except (ValueError, TypeError):
                    pass
                self._last_progress_at = now
                if self.state != TileState.PLAYING:
                    self._transition_state(TileState.PLAYING)
                    self._loading_pct = 100
                    self._hide_loading_overlay()
                    self.poll_timer.setInterval(250)
                    self.loading_progress_changed.emit(self.stream_id, 100)
                    if use_light:
                        full_st = self.player.get_stats()
                        codec = full_st.get("codec", codec)
                        hwdec = full_st.get("hwdec", hwdec)
                    if not self.cam.get("acodec") and self.cam.get("did") and hasattr(self.player, "get_property"):
                        try:
                            ac_raw = str(self.player.get_property("track-list/1/codec") or "").lower()
                            learned = ""
                            if "opus" in ac_raw:
                                learned = "opus"
                            elif "pcm_alaw" in ac_raw or "pcma" in ac_raw:
                                sr = str(self.player.get_property("track-list/1/demux-samplerate") or "8000").strip()
                                learned = "pcma:16000" if sr == "16000" else "pcma:8000"
                            if learned:
                                self.cam["acodec"] = learned
                                did_val = str(self.cam["did"])
                                def _persist_acodec(d: str = did_val, ac: str = learned) -> None:
                                    try:
                                        cfg_c = backend.load_config()
                                        meta = cfg_c.setdefault("camera_meta", {})
                                        entry = meta.setdefault(d, {})
                                        if entry.get("acodec") != ac:
                                            entry["acodec"] = ac
                                            backend.save_config(cfg_c)
                                    except Exception:
                                        pass
                                threading.Thread(target=_persist_acodec, daemon=True).start()
                        except Exception:
                            pass
                    if self._playback_url and self._sd_playback_mode:
                        self.toast_requested.emit(f"回看已开始 ({self._sd_speed}×)" if self._sd_speed > 1 else "回看已开始")
                    if self._live_recovering:
                        self._live_recovering = False
                        if not self._sd_playback_mode:
                            self.toast_requested.emit("已返回实时画面")
                if not self._first_frame_at:
                    self._first_frame_at = now
                elif now - self._first_frame_at >= 10.0:
                    self.retry_count = 0
                if self._sd_playback_mode:
                    self.set_sd_playback_badge(True, self._sd_speed)
                else:
                    iw = int(w)
                    res_short = "4K" if iw >= 3000 else ("3K" if iw >= 2600 else ("2K" if iw >= 2000 else ("1080P" if iw >= 1800 else f"{w}×{h}")))
                    hw_short = "VT" if "videotoolbox" in hwdec else (hwdec.upper() if hwdec and hwdec != "no" else "CPU")
                    badge_sig = f"live|{res_short}|{codec}|{w}x{h}|{hw_short}|{CURRENT_THEME}"
                    if badge_sig != self._last_badge_sig:
                        self._last_badge_sig = badge_sig
                        self.status_lbl.setText(res_short)
                        self.status_lbl.setStyleSheet(
                            f"background:{tc('live_badge_bg')};color:{tc('live_badge_fg')};border:1px solid {tc('live_badge_border')};"
                            f"border-radius:4px;padding:0px 5px;font-size:9.5px;font-weight:600;font-family:{_MONO_FONT};"
                        )
                        self.status_lbl.setToolTip(f"{codec or 'LIVE'} {w}×{h} · {hw_short}")
                if self.state == TileState.PLAYING:
                    self._stats_dirty = False
            elif self._first_frame_at and (now - self._last_progress_at > 20.0):
                # Stall watchdog: stream froze without END_FILE
                self._first_frame_at = 0.0
                self.retry_count += 1
                self._set_status("画面卡住，正在重连…", "#f87171")
                self.reconnect()
        elif not self._first_frame_at and self._connect_started_at and (now - self._connect_started_at > 22.0) and not self.retry_timer.isActive():
            # First-frame timeout watchdog
            self.retry_count += 1
            self._set_status("连接超时，正在重连…", "#f87171")
            self.reconnect()

    def _open_more_menu(self) -> None:
        menu = QMenu(self)
        a_primary = menu.addAction("设为主屏") if not self._is_primary else None
        if a_primary is not None:
            menu.addSeparator()
        q_menu = menu.addMenu("清晰度")
        cur_sub = str(self.cam.get("subtype", "hd"))
        for label, sub in [("超清 (HD)", "hd"), ("流畅 (SD)", "sd"), ("默认", "auto")]:
            mark = "✓ " if cur_sub == sub else ""
            act = q_menu.addAction(f"{mark}{label}")
            act.triggered.connect(lambda _=False, s=sub: self.quality_requested.emit(self.stream_id, s))
        a_ptz = menu.addAction("云台控制") if self.cam.get("ptz", True) else None
        a_reset_zoom = menu.addAction("还原缩放 (1.0×)") if self.zoom_level > 0.01 else None
        menu.addSeparator()
        a_reconn = menu.addAction("重新连接")
        a_wake = menu.addAction("唤醒摄像头")
        a_sleep = menu.addAction("休眠摄像头")
        menu.addSeparator()
        a_close = menu.addAction("移出画面")
        chosen = qt_exec(menu, self.cursor().pos())
        if a_primary is not None and chosen == a_primary:
            self.promote_requested.emit(self.stream_id)
        elif a_ptz is not None and chosen == a_ptz:
            self._open_ptz()
        elif a_reset_zoom is not None and chosen == a_reset_zoom:
            self.reset_zoom()
        elif chosen == a_reconn:
            self.reconnect()
        elif chosen == a_wake:
            self.power_requested.emit(self.stream_id, True)
        elif chosen == a_sleep:
            self.power_requested.emit(self.stream_id, False)
        elif chosen == a_close:
            self.close_requested.emit(self.stream_id)

    def enterEvent(self, event: Any) -> None:
        self._hovered = True
        self._sync_tile_bar()
        super().enterEvent(event)

    def leaveEvent(self, event: Any) -> None:
        self._hovered = False
        self._sync_tile_bar()
        super().leaveEvent(event)

    def _sync_audio_ui(self) -> None:
        self.mute_btn.setIcon(make_vec_icon("volume-off" if self.muted else "volume-on", tc("icon") if self.muted else tc("status_ok"), 13))
        self.mute_btn.setToolTip(
            "取消静音（快捷键 M，滚轮调音量）" if self.muted else f"静音 · 当前音量 {self.volume}%（快捷键 M / ↑ / ↓）"
        )
        self.vol_slider.blockSignals(True)
        self.vol_slider.setValue(0 if self.muted else self.volume)
        self.vol_slider.blockSignals(False)
        self.vol_slider.setToolTip(f"音量 {self.volume}%（快捷键 ↑/↓）")
        self.vol_val_lbl.setText(f"{0 if self.muted else self.volume}%")
        self.vol_slider.setVisible(not self.muted)
        self.vol_cluster.setVisible(not self.muted)

    def _on_vol_slider_changed(self, value: int) -> None:
        self.set_volume(int(value))

    def set_volume(self, volume: int, *, unmute_if_nonzero: bool = True, emit_signal: bool = True) -> int:
        vol = max(0, min(100, int(volume)))
        if vol == 0:
            self.volume = 0
            self.muted = True
            if self.player:
                try:
                    self.player.set_volume(0)
                    self.player.set_mute(True)
                except Exception:
                    pass
        else:
            self.volume = vol
            self._last_nonzero_volume = vol
            if unmute_if_nonzero:
                self.muted = False
            if self.player:
                try:
                    self.player.set_volume(vol)
                    if unmute_if_nonzero:
                        self.player.set_mute(False)
                except Exception:
                    pass
        self._sync_audio_ui()
        if emit_signal:
            self.volume_changed.emit(self.stream_id, vol)
        self.playback_state_changed.emit(self.stream_id)
        return self.volume

    def adjust_volume(self, delta: int) -> int:
        if self.muted:
            base = self._last_nonzero_volume if self.volume == 0 else self.volume
            target = max(0, min(100, base + int(delta)))
        else:
            target = max(0, min(100, self.volume + int(delta)))
        return self.set_volume(target, unmute_if_nonzero=True)

    def toggle_mute(self) -> None:
        if self.muted:
            self.muted = False
            if self.volume <= 0:
                self.volume = max(10, self._last_nonzero_volume)
            if self.player:
                try:
                    self.player.set_volume(self.volume)
                    self.player.set_mute(False)
                except Exception:
                    pass
        else:
            self.muted = True
            if self.player:
                try:
                    self.player.set_mute(True)
                except Exception:
                    pass
        self._sync_audio_ui()
        self.playback_state_changed.emit(self.stream_id)

    def take_snapshot(self, silent: bool = False) -> bool:
        if not self.player:
            return False
        snap_dir, _, _ = backend.get_media_dirs()
        ts = time.strftime("%Y%m%d_%H%M%S")
        prefix = backend.sanitize_stream_name(self.cam.get("name") or self.stream_id, "cam")
        out = backend.unique_media_path(snap_dir, f"{prefix}_{ts}", ".jpg")
        ok = self.player.screenshot(out)
        if not silent:
            self.toast_requested.emit(f"截图已保存: {out.name}" if ok else "截图失败：画面尚未加载")
        return ok

    def _active_go2rtc_stream_name(self) -> str:
        if self._playback_url:
            path = urllib.parse.urlparse(self._playback_url).path.lstrip("/")
            if path:
                return path
        return self.stream_id

    def _stop_recorder(self) -> tuple[bool, str]:
        rec = self._recorder
        self._recorder = None
        if rec is None:
            return False, ""
        try:
            ok = rec.stop(timeout=2.0)
            return ok, rec.error
        except Exception as exc:
            return False, str(exc)

    def _stop_recorder_async(self, rec: Optional[backend.Go2RTCStreamRecorder], rec_path: Optional[Path]) -> None:
        if rec is None:
            return
        if rec.done_ev.is_set():
            try:
                ok = rec.stop(timeout=0.5)
                err = rec.error
            except Exception as exc:
                ok, err = False, str(exc)
            self._on_async_record_stopped(rec_path, ok, err)
            return

        def _bg() -> None:
            try:
                ok = rec.stop(timeout=2.0)
                err = rec.error
            except Exception as exc:
                ok, err = False, str(exc)
            try:
                self._record_stopped.emit(rec_path, bool(ok), str(err or ""))
            except RuntimeError:
                pass

        threading.Thread(target=_bg, name=f"stop-rec-{self.stream_id}", daemon=True).start()

    def _on_async_record_stopped(self, rec_path: Optional[Path], saved_ok: bool, rec_err: str) -> None:
        if self._destroyed:
            return
        if saved_ok and rec_path and rec_path.exists():
            mb = rec_path.stat().st_size / (1024 * 1024)
            if rec_err:
                self.toast_requested.emit(f"录像已保存（期间连接中断：{rec_err}）：{rec_path.name} ({mb:.2f} MB)")
            else:
                self.toast_requested.emit(f"录像已保存：{rec_path.name} ({mb:.2f} MB)")
        elif rec_err:
            self.toast_requested.emit(f"录像失败：{rec_err}")
        else:
            self.toast_requested.emit("录像已停止，未录到有效画面")

    def _reset_record_ui(self) -> None:
        self.recording = False
        self._rec_last_sec = -1
        self.setProperty("recording", False)
        self.rec_btn.setProperty("danger", False)
        self.rec_btn.setText("")
        self.rec_btn.setFixedSize(24, 20)
        self.rec_btn.setIcon(make_vec_icon("record", tc("icon"), 13))
        self._hovered = self.underMouse()
        self._sync_tile_bar()
        self.style().unpolish(self)
        self.style().polish(self)
        self.rec_btn.style().unpolish(self.rec_btn)
        self.rec_btn.style().polish(self.rec_btn)

    def toggle_record(self) -> None:
        if self.recording:
            rec = self._recorder
            rec_path = self.rec_path
            self._recorder = None
            self._reset_record_ui()
            self._stop_recorder_async(rec, rec_path)
            return

        if not self.player or self.state != TileState.PLAYING:
            self.toast_requested.emit("请等画面显示后再录像")
            return

        _, rec_dir, _ = backend.get_media_dirs()
        ts = time.strftime("%Y%m%d_%H%M%S")
        prefix = backend.sanitize_stream_name(self.cam.get("name") or self.stream_id, "cam")
        out = rec_dir / f"{prefix}_{ts}.mp4"
        suffix = 1
        while out.exists():
            out = rec_dir / f"{prefix}_{ts}_{suffix}.mp4"
            suffix += 1
        recorder = backend.Go2RTCStreamRecorder(self._active_go2rtc_stream_name(), out)
        if recorder.start():
            self._recorder = recorder
            self.recording = True
            self.rec_path = out
            self.rec_started_at = time.monotonic()
            self._rec_last_sec = 0
            self.setProperty("recording", True)
            self._sync_tile_bar()
            self.rec_btn.setProperty("danger", True)
            self.rec_btn.setFixedSize(56, 20)
            self.rec_btn.setIcon(make_vec_icon("stop", "#fca5a5", 11))
            self.rec_btn.setText(" 00:00")
            self.style().unpolish(self)
            self.style().polish(self)
            self.rec_btn.style().unpolish(self.rec_btn)
            self.rec_btn.style().polish(self.rec_btn)
            self.toast_requested.emit(f"开始录像: {out.name}")
        else:
            self.toast_requested.emit("启动录像失败：请先连接画面")

    def _open_ptz(self) -> None:
        self.ptz_open_requested.emit(self.stream_id)

    def update_camera_meta(self, cam: Dict[str, Any]) -> None:
        self.cam = cam
        name = cam.get("name", self.stream_id)
        self.name_lbl.setText(name)
        self.name_lbl.setToolTip(name)
        self._loading_name_lbl.setText(name)
        self._standby_name.setText(name)
        self.ptz_btn.setVisible(bool(cam.get("ptz", True)))
        self.online_dot.setStyleSheet(
            f"color:{tc('online_dot') if cam.get('online', True) else tc('offline_dot')};font-size:8px;background:transparent;"
        )

    def shutdown_player(self) -> None:
        self._transition_state(TileState.DESTROYED, bump_gen=True)
        self._hide_loading_overlay()
        self.poll_timer.stop()
        self.stats_timer.stop()
        self.retry_timer.stop()
        if self.gl_surface is not None:
            self.gl_surface.cleanup_gl()
        if self.recording:
            self._stop_recorder()
            self.recording = False
        if self.player:
            self.player.destroy()
            self.player = None


class Timeline24hWidget(QWidget):
    """UniFi Protect-style 24-hour visual event & recording timeline bar."""

    clip_clicked = Signal(dict)

    def __init__(self, parent: Optional[QWidget] = None) -> None:
        super().__init__(parent)
        self.clips: List[Dict[str, Any]] = []
        self.selected_id: str = ""
        self._hit_rects: List[tuple[QRectF, Dict[str, Any]]] = []
        self.setFixedHeight(40)
        self.setCursor(Qt.CursorShape.PointingHandCursor)

    def set_clips(self, clips: List[Dict[str, Any]], selected_id: str = "") -> None:
        self.clips = clips
        self.selected_id = selected_id
        self.update()

    def paintEvent(self, _ev: Any) -> None:
        p = QPainter(self)
        p.setRenderHint(QRenderHint.Antialiasing, True)
        w = float(self.width())
        now_ts = time.time()
        start_ts = now_ts - 24 * 3600

        # Base track
        p.setPen(Qt.PenStyle.NoPen)
        p.setBrush(QColor(*tc("tl24_track")))
        p.drawRoundedRect(QRectF(8, 6, max(10.0, w - 16), 13), 3, 3)

        # 3-hour ticks
        p.setPen(QColor(*tc("tl24_tick")))
        font = p.font()
        font.setPointSize(8)
        p.setFont(font)
        track_w = max(10.0, w - 16)
        for idx in range(9):
            frac = idx / 8.0
            x = 8.0 + frac * track_w
            p.drawLine(QPointF(x, 20), QPointF(x, 25))
            lbl = "现在" if idx == 8 else time.strftime("%H:%M", time.localtime(start_ts + idx * 3 * 3600))
            tx = max(4.0, min(w - 34.0, x - 14.0))
            p.drawText(QRectF(tx, 26, 32, 13), Qt.AlignmentFlag.AlignCenter, lbl)

        # Event / recording markers
        self._hit_rects = []
        for clip in self.clips:
            ts = float(clip.get("ts", 0))
            if start_ts <= ts <= now_ts:
                frac = (ts - start_ts) / (24 * 3600)
                x = 8.0 + frac * track_w
                is_sel = clip.get("id") == self.selected_id
                is_cloud = bool(clip.get("is_cloud"))
                col = QColor(tc("tl24_sel")) if is_sel else (QColor(tc("tl24_cloud")) if is_cloud else QColor(tc("tl24_local")))
                bw = 6.0 if is_sel else 4.0
                bh = 17.0 if is_sel else 13.0
                r = QRectF(x - bw / 2, 12.5 - bh / 2, bw, bh)
                p.setPen(Qt.PenStyle.NoPen)
                p.setBrush(col)
                p.drawRoundedRect(r, 1.8, 1.8)
                self._hit_rects.append((r.adjusted(-5, -4, 5, 4), clip))
        p.end()

    def mousePressEvent(self, ev: Any) -> None:
        pos = event_pos(ev)
        for rect, clip in reversed(self._hit_rects):
            if rect.contains(pos):
                self.clip_clicked.emit(clip)
                return


class SDTimelineWidget(QWidget):
    """Interactive zoomable 24-hour MicroSD timeline ruler (bronze/amber continuous + event bars)."""

    seek_requested = Signal(object)
    zoom_changed = Signal(int)

    ZOOM_PRESETS: List[tuple[int, str]] = [
        (60, "1分钟"),
        (300, "5分钟"),
        (900, "15分钟"),
        (1800, "30分钟"),
        (3600, "1小时"),
        (7200, "2小时"),
        (14400, "4小时"),
        (28800, "8小时"),
        (86400, "24小时"),
    ]

    def __init__(self, parent: Optional[QWidget] = None) -> None:
        super().__init__(parent)
        self.segments: List[Dict[str, Any]] = []
        self.day_segments: List[Dict[str, Any]] = []
        self.day_str: str = time.strftime("%Y-%m-%d", time.localtime())
        self.day_start: int = self._parse_day_start(self.day_str)
        self.day_end: int = self.day_start + 86400
        self.zoom_idx: int = 5  # Default 2 hours; wheel/buttons zoom all the way down to 1-minute second-level ruler
        self.view_span: int = self.ZOOM_PRESETS[self.zoom_idx][0]
        self.view_center: float = float(self.day_start + 43200)
        self.playhead_ts: float = 0.0
        self.is_live: bool = False
        self.hover_ts: Optional[float] = None
        self._hover_x: float = 0.0
        self._dragging: bool = False
        self._drag_moved: bool = False
        self._drag_start_x: float = 0.0
        self._drag_start_center: float = 0.0
        self._scrubbing_playhead: bool = False
        self._scrub_ts: Optional[float] = None
        self._last_playhead_px: Optional[int] = None
        self._last_playhead_live: Optional[bool] = None
        self._last_playhead_view: Optional[tuple[float, int, int]] = None
        self._loading_msg: str = ""
        self.setMinimumHeight(48)
        self.setMouseTracking(True)
        self.setCursor(Qt.CursorShape.PointingHandCursor)

    @staticmethod
    def _parse_day_start(day_str: str) -> int:
        try:
            tm = time.strptime(day_str, "%Y-%m-%d")
            return int(time.mktime(tm))
        except Exception:
            now = time.localtime()
            return int(time.mktime((now.tm_year, now.tm_mon, now.tm_mday, 0, 0, 0, 0, 0, -1)))

    def zoom_label(self) -> str:
        return self.ZOOM_PRESETS[self.zoom_idx][1]

    def set_loading(self, msg: str) -> None:
        self._loading_msg = msg
        self.update()

    def set_segments(self, segments: List[Dict[str, Any]], day_str: Optional[str] = None, center_ts: Optional[float] = None) -> None:
        self._loading_msg = ""
        self.segments = segments or []
        if day_str:
            self.set_day(day_str, center_ts=center_ts)
        else:
            self._rebuild_day_segments()
            if center_ts is not None:
                self.view_center = float(center_ts)
                self._clamp_view()
            self.update()

    def set_day(self, day_str: str, center_ts: Optional[float] = None) -> None:
        self.day_str = day_str
        self.day_start = self._parse_day_start(day_str)
        self.day_end = self.day_start + 86400
        self._rebuild_day_segments()
        if center_ts is not None:
            self.view_center = float(center_ts)
        elif self.day_segments:
            last_end = float(self.day_segments[-1]["end"])
            self.view_center = last_end - self.view_span * 0.28
        else:
            self.view_center = float(self.day_start + 43200)
        self._clamp_view()
        self.update()

    def _rebuild_day_segments(self) -> None:
        ds, de = self.day_start, self.day_end
        self.day_segments = [s for s in self.segments if int(s.get("end", 0)) > ds and int(s.get("start", 0)) < de]

    def set_playhead(self, ts: float, is_live: bool = False, auto_follow: bool = True) -> None:
        self.playhead_ts = float(ts)
        self.is_live = is_live
        panned = False
        if auto_follow and not self._dragging and ts > 0 and self.day_start <= ts <= self.day_end:
            vs, ve = self._view_bounds()
            margin = (ve - vs) * 0.08
            if ts < vs + margin or ts > ve - margin:
                self.view_center = ts
                self._clamp_view()
                panned = True
        view_key = (round(self.view_center, 1), self.view_span, self.width())
        px = int(round(self._ts_to_x(self.playhead_ts))) if self.playhead_ts > 0 else -1
        if (
            not panned
            and px == self._last_playhead_px
            and is_live == self._last_playhead_live
            and view_key == self._last_playhead_view
        ):
            return
        self._last_playhead_px = px
        self._last_playhead_live = is_live
        self._last_playhead_view = view_key
        self.update()

    def _view_bounds(self) -> tuple[float, float]:
        half = self.view_span / 2.0
        return self.view_center - half, self.view_center + half

    def _clamp_view(self) -> None:
        half = self.view_span / 2.0
        if self.view_span >= 86400:
            self.view_center = float(self.day_start + 43200)
        else:
            self.view_center = max(self.day_start + half, min(self.day_end - half, self.view_center))

    def zoom_in(self, anchor_ts: Optional[float] = None) -> str:
        if self.zoom_idx > 0:
            self._set_zoom_idx(self.zoom_idx - 1, anchor_ts)
        return self.zoom_label()

    def zoom_out(self, anchor_ts: Optional[float] = None) -> str:
        if self.zoom_idx < len(self.ZOOM_PRESETS) - 1:
            self._set_zoom_idx(self.zoom_idx + 1, anchor_ts)
        return self.zoom_label()

    def pan_by_fraction(self, frac: float) -> None:
        self.view_center += float(self.view_span) * float(frac)
        self._clamp_view()
        self.update()

    def _set_zoom_idx(self, idx: int, anchor_ts: Optional[float] = None) -> None:
        old_span = float(self.view_span)
        self.zoom_idx = max(0, min(len(self.ZOOM_PRESETS) - 1, idx))
        self.view_span = self.ZOOM_PRESETS[self.zoom_idx][0]
        if anchor_ts is not None and old_span > 0:
            rel = (anchor_ts - self.view_center) / old_span
            self.view_center = anchor_ts - rel * self.view_span
        elif self.playhead_ts > 0 and self.day_start <= self.playhead_ts <= self.day_end:
            self.view_center = self.playhead_ts
        self._clamp_view()
        self.zoom_changed.emit(self.view_span)
        self.update()

    def snap_to_recorded(self, target_ts: float) -> Optional[int]:
        if not self.day_segments:
            return None
        t = int(round(target_ts))
        best_seg: Optional[Dict[str, Any]] = None
        best_dist = 10**9
        for s in self.day_segments:
            st = int(s["start"])
            en = int(s["end"])
            if st <= t <= en:
                return max(st, min(en - 1 if en - st > 1 else st, t))
            dist = min(abs(t - st), abs(t - en))
            if dist < best_dist:
                best_dist = dist
                best_seg = s
        if best_seg is not None and best_dist <= 900:
            st = int(best_seg["start"])
            en = int(best_seg["end"])
            if t >= en:
                return max(st, en - 2) if en - st > 2 else st
            return st
        return None

    @staticmethod
    def _parse_seg_type(raw: Any) -> int:
        if isinstance(raw, str):
            low = raw.strip().lower()
            if low == "alarm":
                return 2
            if low == "motion":
                return 1
            try:
                return int(low)
            except ValueError:
                return 0
        try:
            return int(raw or 0)
        except (TypeError, ValueError):
            return 0

    def find_adjacent_event(self, cur_ts: float, direction: int) -> Optional[int]:
        events = [s for s in self.day_segments if self._parse_seg_type(s.get("type", 0)) >= 1]
        if not events:
            return None
        t = int(cur_ts)
        if direction < 0:
            cands = [int(s["start"]) for s in events if int(s["start"]) < t - 5]
            return cands[-1] if cands else int(events[0]["start"])
        cands = [int(s["start"]) for s in events if int(s["start"]) > t + 5]
        return cands[0] if cands else int(events[-1]["start"])

    def _x_to_ts(self, x: float) -> float:
        pad = 6.0
        tw = max(10.0, float(self.width()) - pad * 2.0)
        vs, ve = self._view_bounds()
        frac = max(0.0, min(1.0, (x - pad) / tw))
        return vs + frac * (ve - vs)

    def _ts_to_x(self, ts: float) -> float:
        pad = 6.0
        tw = max(10.0, float(self.width()) - pad * 2.0)
        vs, ve = self._view_bounds()
        return pad + ((ts - vs) / max(1.0, ve - vs)) * tw

    def paintEvent(self, _ev: Any) -> None:
        p = QPainter(self)
        p.setRenderHint(QRenderHint.Antialiasing, True)
        w = float(self.width())
        h = float(self.height())
        pad = 6.0
        track_x = pad
        track_w = max(10.0, w - pad * 2.0)
        track_y = 4.0
        track_h = max(28.0, h - 8.0)
        track_rect = QRectF(track_x, track_y, track_w, track_h)

        # Recessed well (theme-aware)
        p.setPen(QPen(QColor(tc("tl_border")), 1.0))
        p.setBrush(QColor(tc("tl_well")))
        p.drawRoundedRect(track_rect, 6.0, 6.0)

        if self._loading_msg:
            p.setPen(QColor(tc("ink3")))
            f = p.font()
            f.setPointSize(9)
            p.setFont(f)
            p.drawText(track_rect, Qt.AlignmentFlag.AlignCenter, self._loading_msg)
            p.end()
            return

        vs, ve = self._view_bounds()
        span = max(1.0, ve - vs)

        # Clip inside rounded track for recording segments
        p.save()
        clip_path = QPainterPath()
        clip_path.addRoundedRect(track_rect.adjusted(1, 1, -1, -1), 5.0, 5.0)
        p.setClipPath(clip_path)

        # Dedicated 15px crisp ruler strip at bottom so ticks/labels stay 100% legible in both Dark & Light modes
        ruler_h = 15.0
        bar_h = max(12.0, track_h - ruler_h - 1.0)

        # Draw recorded segments (bronze continuous + amber motion/alarm stripes)
        col_normal = QColor(tc("tl_normal"))
        col_motion = QColor(tc("tl_motion"))
        col_alarm = QColor(tc("tl_alarm"))
        p.setPen(Qt.PenStyle.NoPen)
        for s in self.day_segments:
            try:
                st = float(s["start"])
                en = float(s["end"])
            except (KeyError, TypeError, ValueError):
                continue
            if en < vs or st > ve:
                continue
            x0 = track_x + ((max(st, vs) - vs) / span) * track_w
            x1 = track_x + ((min(en, ve) - vs) / span) * track_w
            seg_w = max(1.5, x1 - x0)
            typ = self._parse_seg_type(s.get("type", 0))
            p.setBrush(col_alarm if typ >= 2 else (col_motion if typ == 1 else col_normal))
            p.drawRect(QRectF(x0, track_y + 1.0, seg_w, bar_h))

        # Subtle divider between recording band and time ruler strip
        p.setPen(QPen(QColor(tc("tl_border")), 1.0))
        p.drawLine(QPointF(track_x, track_y + 1.0 + bar_h), QPointF(track_x + track_w, track_y + 1.0 + bar_h))

        # Major & minor ruler ticks (scale cleanly all the way down to 10s / 2s precision)
        show_seconds = False
        if self.view_span <= 60:
            major_step, minor_step, show_seconds = 10, 2, True
        elif self.view_span <= 300:
            major_step, minor_step = 60, 10
        elif self.view_span <= 900:
            major_step, minor_step = 180, 30
        elif self.view_span <= 1800:
            major_step, minor_step = 300, 60
        elif self.view_span <= 3600:
            major_step, minor_step = 600, 120
        elif self.view_span <= 7200:
            major_step, minor_step = 1800, 300
        elif self.view_span <= 14400:
            major_step, minor_step = 3600, 600
        elif self.view_span <= 28800:
            major_step, minor_step = 7200, 1800
        else:
            major_step, minor_step = 10800, 3600

        # Align tick grid to day_start (local midnight)
        first_minor = self.day_start + int(max(0, (vs - self.day_start) // minor_step)) * minor_step
        font = p.font()
        font.setPointSize(8)
        p.setFont(font)

        lbl_w = 54.0 if show_seconds else 38.0
        t = float(first_minor)
        while t <= ve + minor_step:
            if vs <= t <= ve and self.day_start <= t <= self.day_end:
                x = self._ts_to_x(t)
                offset_day = int(round(t - self.day_start))
                is_major = (offset_day % major_step) == 0
                if is_major:
                    p.setPen(QPen(QColor(*tc("tl_tick_major")), 1.0))
                    p.drawLine(QPointF(x, track_y + 1.0), QPointF(x, track_y + track_h - 1.0))
                    if offset_day >= 86400:
                        lbl = "24:00:00" if show_seconds else "24:00"
                    else:
                        lbl = time.strftime("%H:%M:%S" if show_seconds else "%H:%M", time.localtime(t))
                    p.setPen(QColor(*tc("tl_label")))
                    tx = max(track_x + 3.0, min(track_x + track_w - lbl_w, x + 4.0))
                    p.drawText(QRectF(tx, track_y + 1.0 + bar_h, lbl_w, ruler_h), Qt.AlignmentFlag.AlignLeft | Qt.AlignmentFlag.AlignVCenter, lbl)
                else:
                    p.setPen(QPen(QColor(*tc("tl_tick_minor")), 1.0))
                    p.drawLine(QPointF(x, track_y + 1.0 + bar_h), QPointF(x, track_y + 6.0 + bar_h))
            t += minor_step

        # Hover crosshair
        if self.hover_ts is not None and vs <= self.hover_ts <= ve:
            hx = self._ts_to_x(self.hover_ts)
            p.setPen(QPen(QColor(*tc("tl_hover_line")), 1.0))
            p.drawLine(QPointF(hx, track_y + 1.0), QPointF(hx, track_y + track_h - 1.0))

        # Active playhead needle
        if self.playhead_ts > 0 and vs <= self.playhead_ts <= ve:
            px = self._ts_to_x(self.playhead_ts)
            p.setPen(QPen(QColor(tc("tl_needle")), 2.0))
            p.drawLine(QPointF(px, track_y + 1.0), QPointF(px, track_y + track_h - 1.0))
            p.setPen(Qt.PenStyle.NoPen)
            p.setBrush(QColor(tc("tl_needle")))
            p.drawPolygon(QPolygonF([QPointF(px - 4.5, track_y + 1.0), QPointF(px + 4.5, track_y + 1.0), QPointF(px, track_y + 7.5)]))

        if not self.day_segments:
            p.setPen(QColor(tc("ink3")))
            p.drawText(QRectF(track_x, track_y, track_w, bar_h), Qt.AlignmentFlag.AlignCenter, "当天无 SD 卡录像")

        p.restore()

        # Floating hover timestamp pill (unclipped so it stays sharp above ruler)
        if self.hover_ts is not None and vs <= self.hover_ts <= ve:
            hx = self._ts_to_x(self.hover_ts)
            htxt = time.strftime("%H:%M:%S", time.localtime(self.hover_ts))
            pw, ph = 58.0, 17.0
            bx = max(track_x + 2.0, min(track_x + track_w - pw - 2.0, hx - pw / 2.0))
            by = track_y + 3.0
            p.setPen(QPen(QColor(tc("tl_hover_border")), 1.0))
            p.setBrush(QColor(*tc("tl_hover_bg")))
            p.drawRoundedRect(QRectF(bx, by, pw, ph), 4.0, 4.0)
            p.setPen(QColor(tc("tl_hover_fg")))
            f2 = p.font()
            f2.setPointSize(8)
            p.setFont(f2)
            p.drawText(QRectF(bx, by, pw, ph), Qt.AlignmentFlag.AlignCenter, htxt)

        p.end()

    def mousePressEvent(self, ev: Any) -> None:
        if ev.button() == Qt.MouseButton.LeftButton:
            x = float(event_pos(ev).x())
            if self.day_segments and self.playhead_ts > 0:
                vs, ve = self._view_bounds()
                if vs <= self.playhead_ts <= ve and abs(x - self._ts_to_x(self.playhead_ts)) <= 14.0:
                    self._scrubbing_playhead = True
                    ts = max(float(self.day_start), min(float(self.day_end - 1), self._x_to_ts(x)))
                    self._scrub_ts = ts
                    self.playhead_ts = ts
                    self.hover_ts = ts
                    self.is_live = False
                    self.setCursor(Qt.CursorShape.SizeHorCursor)
                    self.update()
                    return
            self._dragging = True
            self._drag_moved = False
            self._drag_start_x = x
            self._drag_start_center = self.view_center
            self.setCursor(Qt.CursorShape.ClosedHandCursor)

    def mouseMoveEvent(self, ev: Any) -> None:
        x = float(event_pos(ev).x())
        self._hover_x = x
        if self._scrubbing_playhead:
            ts = max(float(self.day_start), min(float(self.day_end - 1), self._x_to_ts(x)))
            self._scrub_ts = ts
            self.playhead_ts = ts
            self.hover_ts = ts
            self.is_live = False
            self.update()
            return
        if self._dragging:
            dx = x - self._drag_start_x
            if abs(dx) > 4.0:
                self._drag_moved = True
            if self._drag_moved:
                track_w = max(10.0, float(self.width()) - 12.0)
                dt = -(dx / track_w) * self.view_span
                self.view_center = self._drag_start_center + dt
                self._clamp_view()
        self.hover_ts = self._x_to_ts(x)
        self.update()

    def mouseReleaseEvent(self, ev: Any) -> None:
        if ev.button() == Qt.MouseButton.LeftButton and self._scrubbing_playhead:
            raw_ts = self._scrub_ts if self._scrub_ts is not None else self._x_to_ts(float(event_pos(ev).x()))
            self._scrubbing_playhead = False
            self._scrub_ts = None
            self.setCursor(Qt.CursorShape.PointingHandCursor)
            snapped = self.snap_to_recorded(raw_ts)
            if snapped is not None:
                self.playhead_ts = float(snapped)
                self.is_live = False
                self.update()
                self.seek_requested.emit(snapped)
            else:
                self.update()
            return
        if ev.button() == Qt.MouseButton.LeftButton and self._dragging:
            moved = self._drag_moved
            self._dragging = False
            self._drag_moved = False
            self.setCursor(Qt.CursorShape.PointingHandCursor)
            if not moved:
                ts = self._x_to_ts(float(event_pos(ev).x()))
                snapped = self.snap_to_recorded(ts)
                if snapped is not None:
                    self.playhead_ts = float(snapped)
                    self.is_live = False
                    self.update()
                    self.seek_requested.emit(snapped)

    def leaveEvent(self, _ev: Any) -> None:
        if not self._scrubbing_playhead:
            self.hover_ts = None
        if not self._dragging and not self._scrubbing_playhead:
            self.setCursor(Qt.CursorShape.PointingHandCursor)
        self.update()

    def wheelEvent(self, ev: Any) -> None:
        delta = ev.angleDelta().y() or ev.angleDelta().x()
        if delta == 0:
            return
        anchor = self._x_to_ts(float(event_pos(ev).x()))
        if delta > 0:
            self.zoom_in(anchor_ts=anchor)
        else:
            self.zoom_out(anchor_ts=anchor)
        ev.accept()


class CloudHLSProxy:
    """Tiny local HTTP proxy on 127.0.0.1 rewriting Xiaomi's extensionless AES-128 HLS URLs
    into standard /key.key + /seg_N.mp4 endpoints so EVERY libmpv/FFmpeg build plays them
    natively with zero special flags, full seeking, and 1x/2x/4x speed."""

    def __init__(self, m3u8_text: str) -> None:
        import re
        import threading
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

        routes: Dict[str, str] = {}
        key_idx = 0
        seg_idx = 0
        out_lines: List[str] = []

        def _rewrite_key(m: Any) -> str:
            nonlocal key_idx
            k = f"/key_{key_idx}.key"
            key_idx += 1
            routes[k] = m.group(1)
            return f'URI="http://127.0.0.1:{{PORT}}{k}"'

        for line in m3u8_text.splitlines():
            s = line.strip()
            if s.startswith("#EXT-X-KEY:") and 'URI="' in s:
                line = re.sub(r'URI="([^"]+)"', _rewrite_key, line)
            elif s.startswith("http://") or s.startswith("https://"):
                k = f"/seg_{seg_idx}.mp4"
                routes[k] = s
                seg_idx += 1
                line = "http://127.0.0.1:{PORT}" + k
            out_lines.append(line)

        playlist_holder: List[bytes] = [b""]

        class _Handler(BaseHTTPRequestHandler):
            def log_message(self, *args: Any) -> None:
                pass

            def do_GET(self) -> None:
                host_hdr = (self.headers.get("Host") or "").strip().lower()
                srv_port = getattr(getattr(self, "server", None), "server_address", ("127.0.0.1", 0))[1]
                if host_hdr and host_hdr not in (f"127.0.0.1:{srv_port}", f"localhost:{srv_port}"):
                    self.send_response(403)
                    self.end_headers()
                    return
                path = self.path.split("?", 1)[0]
                if path == "/playlist.m3u8":
                    body = playlist_holder[0]
                    self.send_response(200)
                    self.send_header("Content-Type", "application/vnd.apple.mpegurl")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                    return
                target = routes.get(path)
                if not target:
                    self.send_response(404)
                    self.end_headers()
                    return
                try:
                    req = urllib.request.Request(target, headers={"User-Agent": "Mozilla/5.0"})
                    with urllib.request.urlopen(req, timeout=15) as r:
                        ctype = "video/mp4" if path.endswith(".mp4") else "application/octet-stream"
                        clen = r.headers.get("Content-Length")
                        self.send_response(200)
                        self.send_header("Content-Type", ctype)
                        if clen and clen.isdigit():
                            self.send_header("Content-Length", clen)
                        self.end_headers()
                        shutil.copyfileobj(r, self.wfile, 256 * 1024)
                except Exception:
                    try:
                        self.send_response(502)
                        self.end_headers()
                    except Exception:
                        pass

        self._srv = ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
        self.port: int = self._srv.server_address[1]
        playlist_holder[0] = "\n".join(out_lines).replace("{PORT}", str(self.port)).encode("utf-8")
        self.url: str = f"http://127.0.0.1:{self.port}/playlist.m3u8"
        self._thread = threading.Thread(target=self._srv.serve_forever, daemon=True)
        self._thread.start()

    def stop(self) -> None:
        import threading

        srv = self._srv

        def _shutdown() -> None:
            try:
                srv.shutdown()
                srv.server_close()
            except Exception:
                pass

        threading.Thread(target=_shutdown, name="hls-proxy-stop", daemon=True).start()


class PlaybackDialog(QDialog):
    """Minimalist native libmpv playback dialog with seek scrubber, pause/resume & 1x/2x/4x speed."""

    def __init__(
        self,
        title: str,
        media_url: str,
        parent: Optional[QWidget] = None,
        hls_proxy: Optional[CloudHLSProxy] = None,
        volume: int = 100,
    ) -> None:
        super().__init__(parent)
        self.setWindowTitle(f"CamDeck · {title}")
        self.resize(960, 620)
        if IS_WIN:
            QTimer.singleShot(0, lambda: _apply_win_dark_titlebar(int(self.winId())))
        self.media_url = media_url
        self._hls_proxy = hls_proxy
        self.player: Optional[MpvPlayer] = None
        self.gl_surface: Optional[Any] = None
        self._paused: bool = False
        self._muted: bool = False
        self._volume: int = max(0, min(100, int(volume)))
        self._last_nonzero_volume: int = self._volume if self._volume > 0 else 80
        self._seeking: bool = False
        self._duration: float = 0.0
        self._closed: bool = False

        lay = QVBoxLayout(self)
        lay.setContentsMargins(0, 0, 0, 0)
        lay.setSpacing(0)

        self.surface_holder = QWidget(self)
        self.surface_holder.setStyleSheet("background:#000000;")
        shl = QVBoxLayout(self.surface_holder)
        shl.setContentsMargins(0, 0, 0, 0)
        if IS_MAC and MpvGLSurface is not None:
            self.player = MpvPlayer(backend.BIN_DIR, use_opengl_render=True, fit_mode="fit")
            self.player.set_volume(self._volume)
            self.player.set_mute(False)
            self.gl_surface = MpvGLSurface(self.player, self.surface_holder)
            shl.addWidget(self.gl_surface)
        else:
            self.win_surface = QWidget(self.surface_holder)
            self.win_surface.setAttribute(Qt.WidgetAttribute.WA_NativeWindow, True)
            self.win_surface.setAttribute(Qt.WidgetAttribute.WA_DontCreateNativeAncestors, True)
            self.win_surface.setStyleSheet("background:#000000;")
            shl.addWidget(self.win_surface)
        lay.addWidget(self.surface_holder, stretch=1)

        ctrl = QFrame(self)
        ctrl.setFixedHeight(64)
        ctrl.setStyleSheet(f"background:{tc('chrome')};border-top:1px solid {tc('sep')};")
        cv = QVBoxLayout(ctrl)
        cv.setContentsMargins(12, 6, 12, 6)
        cv.setSpacing(4)

        self.seek_slider = QSlider(Qt.Orientation.Horizontal)
        self.seek_slider.setRange(0, 1000)
        self.seek_slider.setValue(0)
        self.seek_slider.sliderPressed.connect(lambda: setattr(self, "_seeking", True))
        self.seek_slider.sliderReleased.connect(self._on_seek_commit)
        cv.addWidget(self.seek_slider)

        cl = QHBoxLayout()
        cl.setSpacing(6)

        self.play_btn = QPushButton("暂停")
        self.play_btn.setProperty("seg", True)
        self.play_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.play_btn.clicked.connect(self._toggle_pause)
        cl.addWidget(self.play_btn)

        self.time_lbl = QLabel("加载中…")
        self.time_lbl.setStyleSheet(f"color:{tc('ink3')};font-size:11px;background:transparent;")
        cl.addWidget(self.time_lbl)

        lbl = QLabel(title)
        lbl.setStyleSheet(f"color:{tc('ink')};font-size:11.5px;background:transparent;padding-left:6px;")
        cl.addWidget(lbl, stretch=1)

        spd_lbl = QLabel("倍速")
        spd_lbl.setStyleSheet(f"color:{tc('ink3')};font-size:11px;background:transparent;")
        cl.addWidget(spd_lbl)

        self._speed_btns: Dict[int, QPushButton] = {}
        for rate in (1, 2, 4, 8):
            b = QPushButton(f"{rate}×")
            b.setProperty("seg", True)
            b.setProperty("active", rate == 1)
            b.setFocusPolicy(Qt.FocusPolicy.NoFocus)
            b.clicked.connect(lambda _=False, r=rate: self._set_speed(r))
            self._speed_btns[rate] = b
            cl.addWidget(b)

        self.mute_btn = QPushButton()
        self.mute_btn.setProperty("iconBtn", True)
        self.mute_btn.setFixedSize(26, 24)
        self.mute_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.mute_btn.setIcon(make_vec_icon("volume-on", tc("status_ok"), 13))
        self.mute_btn.setToolTip("静音 / 取消静音（快捷键 M）")
        self.mute_btn.clicked.connect(self._toggle_mute)
        cl.addWidget(self.mute_btn)

        self.vol_down_btn = QPushButton("−")
        self.vol_down_btn.setProperty("iconBtn", True)
        self.vol_down_btn.setFixedSize(22, 22)
        self.vol_down_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.vol_down_btn.setAutoRepeat(True)
        self.vol_down_btn.setToolTip("减小音量 5%（快捷键 ↓）")
        self.vol_down_btn.clicked.connect(lambda: self._adjust_volume(-5))
        cl.addWidget(self.vol_down_btn)

        self.vol_slider = QSlider(Qt.Orientation.Horizontal)
        self.vol_slider.setProperty("tileVol", True)
        self.vol_slider.setRange(0, 100)
        self.vol_slider.setValue(self._volume)
        self.vol_slider.setFixedWidth(68)
        self.vol_slider.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.vol_slider.setToolTip(f"音量 {self._volume}%（快捷键 ↑/↓）")
        self.vol_slider.valueChanged.connect(self._set_volume)
        cl.addWidget(self.vol_slider)

        self.vol_up_btn = QPushButton("+")
        self.vol_up_btn.setProperty("iconBtn", True)
        self.vol_up_btn.setFixedSize(22, 22)
        self.vol_up_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.vol_up_btn.setAutoRepeat(True)
        self.vol_up_btn.setToolTip("增大音量 5%（快捷键 ↑）")
        self.vol_up_btn.clicked.connect(lambda: self._adjust_volume(5))
        cl.addWidget(self.vol_up_btn)

        self.vol_val_lbl = QLabel(f"{self._volume}%")
        self.vol_val_lbl.setFixedWidth(34)
        self.vol_val_lbl.setAlignment(Qt.AlignmentFlag.AlignRight | Qt.AlignmentFlag.AlignVCenter)
        self.vol_val_lbl.setStyleSheet(
            f"color:{tc('ink2')};font-size:10.5px;font-weight:600;font-family:{_MONO_FONT};background:transparent;"
        )
        cl.addWidget(self.vol_val_lbl)

        close_b = QPushButton("关闭")
        close_b.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        close_b.clicked.connect(self.accept)
        cl.addWidget(close_b)
        cv.addLayout(cl)
        lay.addWidget(ctrl)

        bind_shortcut(self, "Space", self._toggle_pause)
        bind_shortcut(self, "M", self._toggle_mute)
        bind_shortcut(self, "Up", lambda: self._adjust_volume(5))
        bind_shortcut(self, "Down", lambda: self._adjust_volume(-5))
        self._pos_timer = QTimer(self)
        self._pos_timer.setInterval(250)
        self._pos_timer.timeout.connect(self._sync_progress)
        self.finished.connect(lambda _r: self._cleanup())
        QTimer.singleShot(100, self._start_playback)

    def _start_playback(self) -> None:
        if self._closed:
            return
        if self.player is None and not IS_MAC:
            if not self.isVisible() or self.win_surface.width() < 20 or self.win_surface.height() < 20:
                QTimer.singleShot(100, self._start_playback)
                return
            hwnd = int(self.win_surface.winId())
            if not hwnd:
                QTimer.singleShot(100, self._start_playback)
                return
            self.player = MpvPlayer(backend.BIN_DIR, wid=hwnd, fit_mode="fit")
            self.player.set_volume(self._volume)
            self.player.set_mute(self._muted)
        if self.player:
            self.player.set_property("cache", "yes")
            self.player.set_property("keep-open", "yes")
            self.player.play(self.media_url)
            self._pos_timer.start()

    def _toggle_pause(self) -> None:
        if not self.player:
            return
        self._paused = not self._paused
        self.player.set_property("pause", "yes" if self._paused else "no")
        self.play_btn.setText("播放" if self._paused else "暂停")

    def _sync_audio_ui(self) -> None:
        self.mute_btn.setIcon(make_vec_icon("volume-off" if self._muted else "volume-on", tc("icon") if self._muted else tc("status_ok"), 13))
        self.vol_slider.blockSignals(True)
        self.vol_slider.setValue(0 if self._muted else self._volume)
        self.vol_slider.blockSignals(False)
        self.vol_slider.setToolTip("已静音" if self._muted else f"音量 {self._volume}%（快捷键 ↑/↓）")
        self.vol_val_lbl.setText(f"{0 if self._muted else self._volume}%")

    def _set_volume(self, value: int) -> None:
        vol = max(0, min(100, int(value)))
        if vol == 0:
            self._volume = 0
            self._muted = True
        else:
            self._volume = vol
            self._last_nonzero_volume = vol
            self._muted = False
        if self.player:
            try:
                self.player.set_volume(vol)
                self.player.set_mute(self._muted)
            except Exception:
                pass
        self._sync_audio_ui()

    def _adjust_volume(self, delta: int) -> None:
        base = self._last_nonzero_volume if (self._muted and self._volume == 0) else self._volume
        self._set_volume(max(0, min(100, base + int(delta))))

    def _toggle_mute(self) -> None:
        if self._muted:
            self._muted = False
            if self._volume <= 0:
                self._volume = max(10, self._last_nonzero_volume)
        else:
            self._muted = True
        if self.player:
            try:
                self.player.set_volume(self._volume)
                self.player.set_mute(self._muted)
            except Exception:
                pass
        self._sync_audio_ui()

    def _on_seek_commit(self) -> None:
        self._seeking = False
        if self.player and self._duration > 0:
            target = (self.seek_slider.value() / 1000.0) * self._duration
            self.player.command("seek", f"{target:.2f}", "absolute")

    def _sync_progress(self) -> None:
        if not self.player or self._closed:
            return
        try:
            self.player.poll_events()
            dur = float(self.player.get_property("duration") or 0)
            pos = float(self.player.get_property("time-pos") or 0)
            if dur > 0:
                self._duration = dur
                if not self._seeking:
                    self.seek_slider.setValue(max(0, min(1000, int((pos / dur) * 1000))))
                self.time_lbl.setText(f"{int(pos)//60:02d}:{int(pos)%60:02d} / {int(dur)//60:02d}:{int(dur)%60:02d}")
        except Exception:
            pass

    def _set_speed(self, rate: int) -> None:
        if self.player:
            self.player.set_property("speed", str(rate))
        for r, b in self._speed_btns.items():
            b.setProperty("active", r == rate)
            b.style().unpolish(b)
            b.style().polish(b)

    def _cleanup(self) -> None:
        if self._closed:
            return
        self._closed = True
        self._pos_timer.stop()
        if self.gl_surface is not None:
            self.gl_surface.cleanup_gl()
        if self.player:
            self.player.destroy()
            self.player = None
        if self._hls_proxy is not None:
            self._hls_proxy.stop()
            self._hls_proxy = None

    def closeEvent(self, ev: Any) -> None:
        self._cleanup()
        super().closeEvent(ev)


def _is_doorbell_camera(cam: Optional[Dict[str, Any]]) -> bool:
    if not cam:
        return False
    m = str(cam.get("model") or "").lower()
    return ".cateye." in m or ".lock." in m or "doorbell" in m


class CloudEventsDialog(QDialog):
    """Doorbell & cloud event video browser with embedded libmpv player and decrypted thumbnails."""

    _events_loaded = Signal(list, list, str)  # (events, days, error)
    _thumb_loaded = Signal(str, object)        # (file_id, jpeg_bytes)

    @property
    def base_http(self) -> str:
        return f"http://127.0.0.1:{backend.GO2RTC_PORT}"

    def __init__(
        self,
        cam: Dict[str, Any],
        uid: str,
        region: str,
        volume: int = 80,
        parent: Optional[QWidget] = None,
    ) -> None:
        super().__init__(parent)
        self.cam = cam
        self.uid = uid
        self.region = region or "cn"
        self.setWindowTitle(f"CamDeck · {cam.get('name', '门铃录像')}")
        self.resize(1040, 620)
        if IS_WIN:
            QTimer.singleShot(0, lambda: _apply_win_dark_titlebar(int(self.winId())))

        self.player: Optional[MpvPlayer] = None
        self.gl_surface: Optional[Any] = None
        self._paused: bool = False
        self._muted: bool = True
        self._volume: int = max(0, min(100, int(volume)))
        self._last_nonzero_volume: int = self._volume if self._volume > 0 else 80
        self._seeking: bool = False
        self._duration: float = 0.0
        self._closed: bool = False
        self._events: List[Dict[str, Any]] = []
        self._days: List[str] = []
        self._selected_day: str = ""
        self._active_file_id: str = ""
        self._pending_url: str = ""
        self._thumb_labels: Dict[str, QLabel] = {}
        self._thumb_cache: Dict[str, QPixmap] = {}
        self._day_btns: Dict[str, QPushButton] = {}
        self._row_cards: Dict[str, QFrame] = {}

        self._events_loaded.connect(self._on_events_loaded)
        self._thumb_loaded.connect(self._on_thumb_loaded)

        root = QHBoxLayout(self)
        root.setContentsMargins(0, 0, 0, 0)
        root.setSpacing(0)

        # --- Left: Embedded libmpv player + scrubber ---
        left = QWidget(self)
        ll = QVBoxLayout(left)
        ll.setContentsMargins(0, 0, 0, 0)
        ll.setSpacing(0)

        self.surface_holder = QWidget(left)
        self.surface_holder.setStyleSheet("background:#000000;")
        shl = QVBoxLayout(self.surface_holder)
        shl.setContentsMargins(0, 0, 0, 0)
        if IS_MAC and MpvGLSurface is not None:
            self.player = MpvPlayer(backend.BIN_DIR, use_opengl_render=True, fit_mode="fit")
            self.player.set_volume(self._volume)
            self.player.set_mute(self._muted)
            self.gl_surface = MpvGLSurface(self.player, self.surface_holder)
            shl.addWidget(self.gl_surface)
        else:
            self.win_surface = QWidget(self.surface_holder)
            self.win_surface.setAttribute(Qt.WidgetAttribute.WA_NativeWindow, True)
            self.win_surface.setAttribute(Qt.WidgetAttribute.WA_DontCreateNativeAncestors, True)
            self.win_surface.setStyleSheet("background:#000000;")
            shl.addWidget(self.win_surface)
        ll.addWidget(self.surface_holder, stretch=1)

        ctrl = QFrame(left)
        ctrl.setFixedHeight(66)
        ctrl.setStyleSheet(f"background:{tc('chrome')};border-top:1px solid {tc('sep')};")
        cv = QVBoxLayout(ctrl)
        cv.setContentsMargins(12, 6, 12, 6)
        cv.setSpacing(4)

        self.seek_slider = QSlider(Qt.Orientation.Horizontal)
        self.seek_slider.setRange(0, 1000)
        self.seek_slider.setValue(0)
        self.seek_slider.sliderPressed.connect(lambda: setattr(self, "_seeking", True))
        self.seek_slider.sliderReleased.connect(self._on_seek_commit)
        cv.addWidget(self.seek_slider)

        cl = QHBoxLayout()
        cl.setSpacing(6)
        self.play_btn = QPushButton("暂停")
        self.play_btn.setProperty("seg", True)
        self.play_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.play_btn.clicked.connect(self._toggle_pause)
        cl.addWidget(self.play_btn)

        self.time_lbl = QLabel("加载中…")
        self.time_lbl.setStyleSheet(f"color:{tc('ink3')};font-size:11px;background:transparent;")
        cl.addWidget(self.time_lbl)

        self.now_lbl = QLabel(cam.get("name", "门铃录像"))
        self.now_lbl.setStyleSheet(f"color:{tc('ink')};font-size:11.5px;background:transparent;padding-left:6px;")
        cl.addWidget(self.now_lbl, stretch=1)

        self._speed_btns: Dict[int, QPushButton] = {}
        for rate in (1, 2):
            b = QPushButton(f"{rate}×")
            b.setProperty("seg", True)
            b.setProperty("active", rate == 1)
            b.setFocusPolicy(Qt.FocusPolicy.NoFocus)
            b.clicked.connect(lambda _=False, r=rate: self._set_speed(r))
            self._speed_btns[rate] = b
            cl.addWidget(b)

        self.mute_btn = QPushButton()
        self.mute_btn.setProperty("iconBtn", True)
        self.mute_btn.setFixedSize(26, 24)
        self.mute_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.mute_btn.setIcon(make_vec_icon("volume-off", tc("icon"), 13))
        self.mute_btn.setToolTip("静音 / 取消静音（快捷键 M）")
        self.mute_btn.clicked.connect(self._toggle_mute)
        cl.addWidget(self.mute_btn)

        self.vol_down_btn = QPushButton("−")
        self.vol_down_btn.setProperty("iconBtn", True)
        self.vol_down_btn.setFixedSize(22, 22)
        self.vol_down_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.vol_down_btn.setAutoRepeat(True)
        self.vol_down_btn.setToolTip("减小音量 5%（快捷键 ↓）")
        self.vol_down_btn.clicked.connect(lambda: self._adjust_volume(-5))
        cl.addWidget(self.vol_down_btn)

        self.vol_slider = QSlider(Qt.Orientation.Horizontal)
        self.vol_slider.setProperty("tileVol", True)
        self.vol_slider.setRange(0, 100)
        self.vol_slider.setValue(0 if self._muted else self._volume)
        self.vol_slider.setFixedWidth(64)
        self.vol_slider.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.vol_slider.setToolTip("已静音" if self._muted else f"音量 {self._volume}%（快捷键 ↑/↓）")
        self.vol_slider.valueChanged.connect(self._set_volume)
        cl.addWidget(self.vol_slider)

        self.vol_up_btn = QPushButton("+")
        self.vol_up_btn.setProperty("iconBtn", True)
        self.vol_up_btn.setFixedSize(22, 22)
        self.vol_up_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.vol_up_btn.setAutoRepeat(True)
        self.vol_up_btn.setToolTip("增大音量 5%（快捷键 ↑）")
        self.vol_up_btn.clicked.connect(lambda: self._adjust_volume(5))
        cl.addWidget(self.vol_up_btn)

        self.vol_val_lbl = QLabel(f"{0 if self._muted else self._volume}%")
        self.vol_val_lbl.setFixedWidth(34)
        self.vol_val_lbl.setAlignment(Qt.AlignmentFlag.AlignRight | Qt.AlignmentFlag.AlignVCenter)
        self.vol_val_lbl.setStyleSheet(
            f"color:{tc('ink2')};font-size:10.5px;font-weight:600;font-family:{_MONO_FONT};background:transparent;"
        )
        cl.addWidget(self.vol_val_lbl)

        close_b = QPushButton("关闭")
        close_b.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        close_b.clicked.connect(self.accept)
        cl.addWidget(close_b)
        cv.addLayout(cl)
        ll.addWidget(ctrl)
        root.addWidget(left, stretch=3)

        # --- Right: Date filter + Thumbnail Event List ---
        right = QFrame(self)
        right.setFixedWidth(320)
        right.setStyleSheet(f"background:{tc('well')};border-left:1px solid {tc('sep')};")
        rl = QVBoxLayout(right)
        rl.setContentsMargins(0, 0, 0, 0)
        rl.setSpacing(0)

        head = QFrame(right)
        head.setFixedHeight(44)
        head.setStyleSheet(f"background:{tc('chrome')};border-bottom:1px solid {tc('sep')};")
        hl = QHBoxLayout(head)
        hl.setContentsMargins(12, 0, 10, 0)
        htitle = QLabel("录制记录")
        htitle.setStyleSheet(f"color:{tc('ink')};font-size:12.5px;font-weight:700;background:transparent;")
        hl.addWidget(htitle, stretch=1)
        self.refresh_btn = QPushButton("刷新")
        self.refresh_btn.setProperty("seg", True)
        self.refresh_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.refresh_btn.clicked.connect(self._load_events)
        hl.addWidget(self.refresh_btn)
        rl.addWidget(head)

        self.day_bar = QWidget(right)
        self.day_bar.setStyleSheet(f"background:{tc('chrome')};border-bottom:1px solid {tc('sep')};")
        self.day_layout = QHBoxLayout(self.day_bar)
        self.day_layout.setContentsMargins(8, 6, 8, 6)
        self.day_layout.setSpacing(5)
        self.day_layout.addStretch()
        rl.addWidget(self.day_bar)

        self.scroll = QScrollArea(right)
        self.scroll.setWidgetResizable(True)
        self.scroll.setFrameShape(QFrameShape.NoFrame)
        self.list_container = QWidget()
        self.list_layout = QVBoxLayout(self.list_container)
        self.list_layout.setContentsMargins(8, 8, 8, 8)
        self.list_layout.setSpacing(7)
        self.list_layout.addStretch()
        self.scroll.setWidget(self.list_container)
        rl.addWidget(self.scroll, stretch=1)

        root.addWidget(right)

        bind_shortcut(self, "Space", self._toggle_pause)
        bind_shortcut(self, "M", self._toggle_mute)
        bind_shortcut(self, "Up", lambda: self._adjust_volume(5))
        bind_shortcut(self, "Down", lambda: self._adjust_volume(-5))
        self._pos_timer = QTimer(self)
        self._pos_timer.setInterval(250)
        self._pos_timer.timeout.connect(self._sync_progress)
        self.finished.connect(lambda _r: self._cleanup())
        QTimer.singleShot(80, self._init_win_player_and_load)

    def _init_win_player_and_load(self) -> None:
        if self._closed:
            return
        if self.player is None and not IS_MAC:
            if not self.isVisible() or self.win_surface.width() < 20 or self.win_surface.height() < 20:
                QTimer.singleShot(80, self._init_win_player_and_load)
                return
            hwnd = int(self.win_surface.winId())
            if not hwnd:
                QTimer.singleShot(80, self._init_win_player_and_load)
                return
            self.player = MpvPlayer(backend.BIN_DIR, wid=hwnd, fit_mode="fit")
            self.player.set_volume(self._volume)
            self.player.set_mute(self._muted)
        self._load_events()

    def _load_events(self) -> None:
        self.refresh_btn.setEnabled(False)
        self.time_lbl.setText("正在拉取门铃录像…")

        def _work() -> None:
            try:
                qs = urllib.parse.urlencode({
                    "id": self.uid,
                    "region": self.region,
                    "did": str(self.cam.get("did", "")),
                    "model": str(self.cam.get("model", "")),
                    "days": "7",
                    "limit": "100",
                })
                with urllib.request.urlopen(f"{self.base_http}/api/xiaomi/events?{qs}", timeout=18) as resp:
                    data = json.loads(resp.read().decode("utf-8"))
                self._events_loaded.emit(data.get("events") or [], data.get("days") or [], "")
            except Exception as exc:
                self._events_loaded.emit([], [], str(exc))

        threading.Thread(target=_work, name="doorbell-events", daemon=True).start()

    def _on_events_loaded(self, events: List[Dict[str, Any]], days: List[str], err: str) -> None:
        if self._closed:
            return
        self.refresh_btn.setEnabled(True)
        self._events = events
        self._days = days
        self._render_day_pills()
        self._render_event_rows()
        if err:
            self.time_lbl.setText(f"加载失败：{err}")
            return
        if not events:
            self.time_lbl.setText("近 7 天暂无录制视频")
            return
        if not self._active_file_id:
            self._play_event(events[0])

    def _render_day_pills(self) -> None:
        while self.day_layout.count():
            it = self.day_layout.takeAt(0)
            if it and it.widget():
                it.widget().deleteLater()
        self._day_btns.clear()

        def _add_pill(label: str, day_val: str) -> None:
            b = QPushButton(label)
            b.setProperty("seg", True)
            b.setProperty("active", self._selected_day == day_val)
            b.setFocusPolicy(Qt.FocusPolicy.NoFocus)
            b.clicked.connect(lambda _=False, d=day_val: self._select_day(d))
            self._day_btns[day_val] = b
            self.day_layout.addWidget(b)

        _add_pill("全部", "")
        for d in self._days[:4]:
            parts = d.split("-")
            short = f"{parts[1]}/{parts[2]}" if len(parts) == 3 else d
            _add_pill(short, d)
        self.day_layout.addStretch()

    def _select_day(self, day_val: str) -> None:
        self._selected_day = day_val
        for k, b in self._day_btns.items():
            b.setProperty("active", k == day_val)
            b.style().unpolish(b)
            b.style().polish(b)
        self._render_event_rows()

    def _render_event_rows(self) -> None:
        while self.list_layout.count() > 1:
            it = self.list_layout.takeAt(0)
            if it and it.widget():
                it.widget().deleteLater()
        self._thumb_labels.clear()
        self._row_cards.clear()

        shown = [e for e in self._events if not self._selected_day or e.get("day") == self._selected_day]
        if not shown:
            empty = QLabel("当天暂无录像")
            empty.setAlignment(Qt.AlignmentFlag.AlignCenter)
            empty.setStyleSheet(f"color:{tc('ink3')};padding:28px 8px;background:transparent;")
            self.list_layout.insertWidget(0, empty)
            return

        to_fetch: List[tuple[str, str]] = []
        for ev in shown:
            fid = str(ev.get("file_id", ""))
            active = fid == self._active_file_id
            card = QFrame()
            card.setCursor(Qt.CursorShape.PointingHandCursor)
            card.setStyleSheet(
                f"QFrame {{ background:{tc('card_hover') if active else tc('card')};"
                f"border:1px solid {tc('accent') if active else tc('sep')};border-radius:8px; }}"
            )
            card.mousePressEvent = lambda _e, item=ev: self._play_event(item)
            self._row_cards[fid] = card

            hl = QHBoxLayout(card)
            hl.setContentsMargins(7, 7, 8, 7)
            hl.setSpacing(9)

            thumb = QLabel()
            thumb.setFixedSize(96, 54)
            thumb.setAlignment(Qt.AlignmentFlag.AlignCenter)
            thumb.setStyleSheet("background:#111318;border-radius:6px;border:none;")
            if fid in self._thumb_cache:
                thumb.setPixmap(self._thumb_cache[fid])
            else:
                img_path = str(ev.get("img_url") or "")
                if img_path:
                    to_fetch.append((fid, f"{self.base_http}{img_path}"))
            self._thumb_labels[fid] = thumb
            hl.addWidget(thumb)

            vl = QVBoxLayout()
            vl.setSpacing(3)
            lbl = QLabel(str(ev.get("label") or "门前动态"))
            lbl.setStyleSheet(f"color:{tc('ink')};font-size:12px;font-weight:600;border:none;background:transparent;")
            vl.addWidget(lbl)
            day_s = str(ev.get("day") or "")
            dp = day_s.split("-")
            short_d = f"{dp[1]}/{dp[2]}" if len(dp) == 3 else day_s
            dur_s = max(1, int(round(float(ev.get("duration") or 0))))
            sub = QLabel(f"{short_d} {ev.get('time_str', '')}  ·  {dur_s}s")
            sub.setStyleSheet(f"color:{tc('ink3')};font-size:10.5px;border:none;background:transparent;")
            vl.addWidget(sub)
            vl.addStretch()
            hl.addLayout(vl, stretch=1)
            self.list_layout.insertWidget(self.list_layout.count() - 1, card)

        if to_fetch:
            def _load_thumbs(batch: List[tuple[str, str]]) -> None:
                for fid, img_url in batch:
                    if self._closed:
                        return
                    try:
                        with urllib.request.urlopen(img_url, timeout=12) as resp:
                            raw = resp.read()
                        if raw:
                            self._thumb_loaded.emit(fid, raw)
                    except Exception:
                        continue

            threading.Thread(target=_load_thumbs, args=(to_fetch,), name="doorbell-thumbs", daemon=True).start()

    def _on_thumb_loaded(self, fid: str, raw: bytes) -> None:
        if self._closed:
            return
        pm = QPixmap()
        if pixmap_load_bytes(pm, raw):
            scaled = pm.scaled(96, 54, Qt.AspectRatioMode.KeepAspectRatioByExpanding, Qt.TransformationMode.SmoothTransformation)
            self._thumb_cache[fid] = scaled
            lbl = self._thumb_labels.get(fid)
            if lbl is not None:
                lbl.setPixmap(scaled)

    def _play_event(self, ev: Dict[str, Any]) -> None:
        fid = str(ev.get("file_id", ""))
        if not fid:
            return
        self._active_file_id = fid
        for k, card in self._row_cards.items():
            act = k == fid
            card.setStyleSheet(
                f"QFrame {{ background:{tc('card_hover') if act else tc('card')};"
                f"border:1px solid {tc('accent') if act else tc('sep')};border-radius:8px; }}"
            )
        qs = urllib.parse.urlencode({
            "id": self.uid,
            "region": self.region,
            "did": str(self.cam.get("did", "")),
            "model": str(self.cam.get("model", "")),
            "fileId": fid,
            "isAlarm": "1" if ev.get("is_alarm", True) else "0",
        })
        m3u8_url = f"{self.base_http}/api/xiaomi/events/m3u8?{qs}"
        self._paused = False
        self.play_btn.setText("暂停")
        self.now_lbl.setText(f"{ev.get('label', '门前动态')} · {ev.get('day', '')} {ev.get('time_str', '')}")
        self.time_lbl.setText("加载中…")
        if self.player:
            self.player.set_property("demuxer-lavf-o", "")
            self.player.set_property("cache", "yes")
            self.player.set_property("demuxer-readahead-secs", "10")
            self.player.set_property("video-sync", "audio")
            self.player.set_property("keep-open", "yes")
            self.player.set_property("pause", "no")
            self.player.set_mute(self._muted)
            self.player.set_volume(self._volume)
            self.player.play(m3u8_url)
            self._pos_timer.start()

    def _toggle_pause(self) -> None:
        if not self.player:
            return
        self._paused = not self._paused
        self.player.set_property("pause", "yes" if self._paused else "no")
        self.play_btn.setText("播放" if self._paused else "暂停")

    def _sync_audio_ui(self) -> None:
        self.mute_btn.setIcon(make_vec_icon("volume-off" if self._muted else "volume-on", tc("icon") if self._muted else tc("status_ok"), 13))
        self.vol_slider.blockSignals(True)
        self.vol_slider.setValue(0 if self._muted else self._volume)
        self.vol_slider.blockSignals(False)
        self.vol_slider.setToolTip("已静音" if self._muted else f"音量 {self._volume}%（快捷键 ↑/↓）")
        self.vol_val_lbl.setText(f"{0 if self._muted else self._volume}%")

    def _set_volume(self, value: int) -> None:
        vol = max(0, min(100, int(value)))
        if vol == 0:
            self._volume = 0
            self._muted = True
        else:
            self._volume = vol
            self._last_nonzero_volume = vol
            self._muted = False
        if self.player:
            try:
                self.player.set_volume(vol)
                self.player.set_mute(self._muted)
            except Exception:
                pass
        self._sync_audio_ui()

    def _adjust_volume(self, delta: int) -> None:
        base = self._last_nonzero_volume if (self._muted and self._volume == 0) else self._volume
        self._set_volume(base + int(delta))

    def _toggle_mute(self) -> None:
        self._muted = not self._muted
        if not self._muted and self._volume <= 0:
            self._volume = self._last_nonzero_volume
        if self.player:
            try:
                self.player.set_volume(self._volume)
                self.player.set_mute(self._muted)
            except Exception:
                pass
        self._sync_audio_ui()

    def _set_speed(self, rate: int) -> None:
        if self.player:
            self.player.set_property("speed", str(rate))
        for r, b in self._speed_btns.items():
            b.setProperty("active", r == rate)
            b.style().unpolish(b)
            b.style().polish(b)

    def _on_seek_commit(self) -> None:
        self._seeking = False
        if self.player and self._duration > 0:
            target = (self.seek_slider.value() / 1000.0) * self._duration
            self.player.command("seek", f"{target:.2f}", "absolute")

    def _sync_progress(self) -> None:
        if not self.player or self._closed:
            return
        try:
            self.player.poll_events()
            dur = float(self.player.get_property("duration") or 0)
            pos = float(self.player.get_property("time-pos") or 0)
            if dur > 0:
                self._duration = dur
                if not self._seeking:
                    self.seek_slider.setValue(max(0, min(1000, int((pos / dur) * 1000))))
                self.time_lbl.setText(f"{int(pos)//60:02d}:{int(pos)%60:02d} / {int(dur)//60:02d}:{int(dur)%60:02d}")
        except Exception:
            pass

    def _cleanup(self) -> None:
        if self._closed:
            return
        self._closed = True
        self._pos_timer.stop()
        if self.gl_surface is not None:
            self.gl_surface.cleanup_gl()
        if self.player:
            self.player.destroy()
            self.player = None

    def closeEvent(self, ev: Any) -> None:
        self._cleanup()
        super().closeEvent(ev)


class PlaybackDrawerWidget(_FlutedFrame):
    """Inline Official-Style MicroSD Timeline + Xiaomi Cloud + Local Playback Drawer (plays in-place inside MainWindow!)."""

    play_requested = Signal(dict)
    cloud_refresh_requested = Signal(str)
    sd_refresh_requested = Signal(str)
    sd_seek_requested = Signal(str, object, int)  # (stream_id, target_ts, speed)
    sd_live_requested = Signal(str)
    sd_pause_toggled = Signal(str, bool)
    sd_mute_toggled = Signal(str)
    sd_ptz_toggled = Signal(str)
    sd_cam_changed = Signal(str)
    status_hint = Signal(str)
    close_requested = Signal()

    COMPACT_SD_HEIGHT = 96
    EXPANDED_CLIPS_HEIGHT = 172

    def __init__(self, parent: Optional[QWidget] = None) -> None:
        super().__init__(border_side="top", parent=parent)
        self.setObjectName("playbackDrawer")
        self.setFixedHeight(self.COMPACT_SD_HEIGHT)
        self.source = "sd"
        self.local_clips: List[Dict[str, Any]] = []
        self.cloud_clips: List[Dict[str, Any]] = []
        self.selected_id = ""
        self._sd_days: List[str] = []
        self._sd_selected_day: str = ""
        self._sd_day_btns: Dict[str, QPushButton] = {}
        self._sd_day_page: int = 0
        self._sd_is_playback: bool = False
        self._sd_paused: bool = False
        self._sd_muted: bool = True
        self._sd_speed: int = 1
        self._sd_current_ts: int = 0
        self._ptz_active: bool = False

        lay = QVBoxLayout(self)
        lay.setContentsMargins(0, 0, 0, 0)
        lay.setSpacing(0)

        # --- Unified Single-Row Top Bar (always compact, zero wasted height!) ---
        self._drawer_head = QWidget(self)
        self._drawer_head.setObjectName("drawerHead")
        self._drawer_head.setFixedHeight(32)
        self._drawer_head.setStyleSheet(f"QWidget#drawerHead {{ background: transparent; border-bottom: 1px solid {tc('sep')}; }}")
        hl = QHBoxLayout(self._drawer_head)
        hl.setContentsMargins(10, 0, 8, 0)
        hl.setSpacing(4)

        self.cam_combo = TactileComboBox()
        self.cam_combo.setFixedWidth(148)
        self.cam_combo.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.cam_combo.setVisible(True)
        self.cam_combo.currentIndexChanged.connect(self._on_cam_changed)
        hl.addWidget(self.cam_combo)

        # Inline SD controls right in the top bar (just like the original bottom dock)
        self._sd_head_controls = QWidget(self._drawer_head)
        self._sd_head_controls.setObjectName("transparentHost")
        self._sd_head_controls.setStyleSheet("QWidget#transparentHost { background: transparent; }")
        sd_bar = QHBoxLayout(self._sd_head_controls)
        sd_bar.setContentsMargins(2, 0, 0, 0)
        sd_bar.setSpacing(3)

        self._day_prev_btn = QPushButton()
        self._day_prev_btn.setIcon(make_vec_icon("chev-left", tc("icon_muted"), 11))
        self._day_prev_btn.setIconSize(QSize(11, 11))
        self._day_prev_btn.setFixedSize(20, 22)
        self._day_prev_btn.setProperty("iconBtn", True)
        self._day_prev_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self._day_prev_btn.setToolTip("前一天")
        self._day_prev_btn.clicked.connect(lambda: self._step_sd_day(-1))
        sd_bar.addWidget(self._day_prev_btn)

        self.sd_days_host = QWidget(self._sd_head_controls)
        self.sd_days_host.setObjectName("transparentHost")
        self.sd_days_host.setStyleSheet("QWidget#transparentHost { background: transparent; }")
        self.sd_days_lay = QHBoxLayout(self.sd_days_host)
        self.sd_days_lay.setContentsMargins(0, 0, 0, 0)
        self.sd_days_lay.setSpacing(3)
        sd_bar.addWidget(self.sd_days_host)

        self.sd_live_btn = QPushButton("实时")
        self.sd_live_btn.setProperty("livePill", True)
        self.sd_live_btn.setProperty("active", True)
        self.sd_live_btn.setMinimumWidth(38)
        self.sd_live_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.sd_live_btn.setToolTip("切回实时画面")
        self.sd_live_btn.clicked.connect(self._on_live_clicked)
        sd_bar.addWidget(self.sd_live_btn)

        self._day_next_btn = QPushButton()
        self._day_next_btn.setIcon(make_vec_icon("chev-right", tc("icon_muted"), 11))
        self._day_next_btn.setIconSize(QSize(11, 11))
        self._day_next_btn.setFixedSize(20, 22)
        self._day_next_btn.setProperty("iconBtn", True)
        self._day_next_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self._day_next_btn.setToolTip("后一天")
        self._day_next_btn.clicked.connect(lambda: self._step_sd_day(1))
        sd_bar.addWidget(self._day_next_btn)

        sd_bar.addSpacing(4)
        self.sd_clock_lbl = QLabel("实时直播")
        self.sd_clock_lbl.setMinimumWidth(136)
        self.sd_clock_lbl.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self.sd_clock_lbl.setCursor(Qt.CursorShape.PointingHandCursor)
        self.sd_clock_lbl.setToolTip("点击输入精确时间（HH:MM:SS）跳转")
        self.sd_clock_lbl.mousePressEvent = lambda ev: self._open_exact_time_jump() if ev.button() == Qt.MouseButton.LeftButton else None
        self.sd_clock_lbl.setStyleSheet(
            f"background:{tc('live_badge_bg')};color:{tc('live_badge_fg')};border:1px solid {tc('live_badge_border')};"
            f"border-radius:4px;padding:1px 7px;font-size:10.5px;font-weight:600;font-family:{_MONO_FONT};"
        )
        sd_bar.addWidget(self.sd_clock_lbl)

        sd_bar.addSpacing(4)
        self._sd_speed_btns: Dict[int, QPushButton] = {}
        for rate in PLAYBACK_SPEEDS:
            sb = QPushButton(f"{rate}×")
            sb.setFixedHeight(22)
            sb.setMinimumWidth(28 if rate < 10 else 34)
            sb.setProperty("seg", True)
            sb.setProperty("active", rate == self._sd_speed)
            sb.setFocusPolicy(Qt.FocusPolicy.NoFocus)
            sb.setToolTip(f"回看倍速：{rate}×" + ("（含声音）" if rate == 1 else "（快进）"))
            sb.clicked.connect(lambda _=False, r=rate: self._set_sd_speed(r))
            self._sd_speed_btns[rate] = sb
            sd_bar.addWidget(sb)

        sd_bar.addSpacing(4)
        self.sd_step_back_btn = QPushButton("-10s")
        self.sd_step_back_btn.setFixedHeight(22)
        self.sd_step_back_btn.setProperty("seg", True)
        self.sd_step_back_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.sd_step_back_btn.setToolTip("后退 10 秒（快捷键 ← 后退 5 秒）")
        self.sd_step_back_btn.clicked.connect(lambda: self.step_sd_seconds(-10))
        sd_bar.addWidget(self.sd_step_back_btn)

        self.sd_step_fwd_btn = QPushButton("+10s")
        self.sd_step_fwd_btn.setFixedHeight(22)
        self.sd_step_fwd_btn.setProperty("seg", True)
        self.sd_step_fwd_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.sd_step_fwd_btn.setToolTip("前进 10 秒（快捷键 → 前进 5 秒）")
        self.sd_step_fwd_btn.clicked.connect(lambda: self.step_sd_seconds(10))
        sd_bar.addWidget(self.sd_step_fwd_btn)

        sd_bar.addSpacing(4)
        self.sd_prev_ev_btn = QPushButton("上事件")
        self.sd_prev_ev_btn.setFixedHeight(22)
        self.sd_prev_ev_btn.setProperty("seg", True)
        self.sd_prev_ev_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.sd_prev_ev_btn.setToolTip("跳到上一个移动事件")
        self.sd_prev_ev_btn.clicked.connect(lambda: self._jump_adjacent_event(-1))
        sd_bar.addWidget(self.sd_prev_ev_btn)

        self.sd_next_ev_btn = QPushButton("下事件")
        self.sd_next_ev_btn.setFixedHeight(22)
        self.sd_next_ev_btn.setProperty("seg", True)
        self.sd_next_ev_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.sd_next_ev_btn.setToolTip("跳到下一个移动事件")
        self.sd_next_ev_btn.clicked.connect(lambda: self._jump_adjacent_event(1))
        sd_bar.addWidget(self.sd_next_ev_btn)
        hl.addWidget(self._sd_head_controls)

        self.range_combo = TactileComboBox()
        self.range_combo.setFixedWidth(74)
        self.range_combo.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        for hrs, lbl in [(24, "近24h"), (72, "近3天"), (168, "近7天")]:
            self.range_combo.addItem(lbl, hrs)
        self.range_combo.setCurrentIndex(1)
        self.range_combo.setVisible(False)
        self.range_combo.currentIndexChanged.connect(self._on_cam_changed)
        hl.addWidget(self.range_combo)

        self.count_lbl = QLabel("")
        self.count_lbl.setStyleSheet(f"color:{tc('ink3')};font-size:10.5px;background:transparent;")
        self.count_lbl.setVisible(False)
        hl.addWidget(self.count_lbl)

        self.open_dir_btn = QPushButton("打开目录")
        self.open_dir_btn.setProperty("seg", True)
        self.open_dir_btn.setVisible(False)
        self.open_dir_btn.clicked.connect(self._open_rec_dir)
        hl.addWidget(self.open_dir_btn)

        hl.addStretch()

        self._sd_zoom_host = QWidget(self._drawer_head)
        self._sd_zoom_host.setObjectName("transparentHost")
        self._sd_zoom_host.setStyleSheet("QWidget#transparentHost { background: transparent; }")
        zl = QHBoxLayout(self._sd_zoom_host)
        zl.setContentsMargins(0, 0, 2, 0)
        zl.setSpacing(2)

        self._z_out = QPushButton()
        self._z_out.setIcon(make_vec_icon("minus", tc("icon"), 11))
        self._z_out.setIconSize(QSize(11, 11))
        self._z_out.setFixedSize(22, 22)
        self._z_out.setProperty("iconBtn", True)
        self._z_out.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self._z_out.setToolTip("缩小时间轴")
        self._z_out.clicked.connect(lambda: self.sd_zoom_lbl.setText(self.sd_timeline.zoom_out()))
        zl.addWidget(self._z_out)

        self.sd_zoom_lbl = QLabel("2小时")
        self.sd_zoom_lbl.setFixedWidth(38)
        self.sd_zoom_lbl.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self.sd_zoom_lbl.setStyleSheet(f"color:{tc('ink2')};font-size:10px;background:transparent;")
        zl.addWidget(self.sd_zoom_lbl)

        self._z_in = QPushButton()
        self._z_in.setIcon(make_vec_icon("plus", tc("icon"), 11))
        self._z_in.setIconSize(QSize(11, 11))
        self._z_in.setFixedSize(22, 22)
        self._z_in.setProperty("iconBtn", True)
        self._z_in.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self._z_in.setToolTip("放大时间轴")
        self._z_in.clicked.connect(lambda: self.sd_zoom_lbl.setText(self.sd_timeline.zoom_in()))
        zl.addWidget(self._z_in)
        hl.addWidget(self._sd_zoom_host)

        self._ref_btn = QPushButton()
        self._ref_btn.setIcon(make_vec_icon("refresh", tc("icon_muted"), 12))
        self._ref_btn.setIconSize(QSize(12, 12))
        self._ref_btn.setFixedSize(24, 22)
        self._ref_btn.setProperty("iconBtn", True)
        self._ref_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self._ref_btn.setToolTip("刷新时间轴")
        self._ref_btn.clicked.connect(self.refresh_current)
        hl.addWidget(self._ref_btn)

        self.btn_sd = QPushButton("SD 卡")
        self.btn_sd.setProperty("seg", True)
        self.btn_sd.setProperty("active", True)
        self.btn_sd.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.btn_sd.clicked.connect(lambda: self._switch_source("sd"))
        hl.addWidget(self.btn_sd)

        self.btn_cloud = QPushButton("云端")
        self.btn_cloud.setProperty("seg", True)
        self.btn_cloud.setProperty("active", False)
        self.btn_cloud.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.btn_cloud.clicked.connect(lambda: self._switch_source("cloud"))
        hl.addWidget(self.btn_cloud)

        self.btn_local = QPushButton("本地")
        self.btn_local.setProperty("seg", True)
        self.btn_local.setProperty("active", False)
        self.btn_local.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.btn_local.clicked.connect(lambda: self._switch_source("local"))
        hl.addWidget(self.btn_local)

        self._close_btn = QPushButton()
        self._close_btn.setIcon(make_vec_icon("close", tc("icon_muted"), 11))
        self._close_btn.setIconSize(QSize(11, 11))
        self._close_btn.setFixedSize(22, 22)
        self._close_btn.setProperty("iconBtn", True)
        self._close_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self._close_btn.setToolTip("收起底部回看条 (Ctrl+R)")
        self._close_btn.clicked.connect(self.close_requested.emit)
        hl.addWidget(self._close_btn)
        lay.addWidget(self._drawer_head)

        # --- Compact Bottom SD Card Scrubber Row (Always Ready!) ---
        self.sd_panel = QWidget(self)
        self.sd_panel.setObjectName("transparentHost")
        self.sd_panel.setStyleSheet("QWidget#transparentHost { background: transparent; }")
        sd_main = QHBoxLayout(self.sd_panel)
        sd_main.setContentsMargins(10, 4, 10, 6)
        sd_main.setSpacing(6)

        self.sd_play_btn = QPushButton()
        self.sd_play_btn.setFixedSize(34, 34)
        self.sd_play_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.sd_play_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self.sd_play_btn.setToolTip("暂停 / 继续当前画面")
        self.sd_play_btn.clicked.connect(self._on_sd_pause_clicked)
        self._style_sd_play_btn()
        sd_main.addWidget(self.sd_play_btn, alignment=Qt.AlignmentFlag.AlignVCenter)

        self.sd_ptz_btn = QPushButton()
        self.sd_ptz_btn.setFixedSize(32, 32)
        self.sd_ptz_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.sd_ptz_btn.setCursor(Qt.CursorShape.PointingHandCursor)
        self.sd_ptz_btn.setProperty("iconBtn", True)
        self.sd_ptz_btn.setToolTip("云台摇杆")
        self.sd_ptz_btn.clicked.connect(lambda: self.sd_ptz_toggled.emit(self.current_sid()))
        self._style_sd_ptz_btn(False)
        sd_main.addWidget(self.sd_ptz_btn, alignment=Qt.AlignmentFlag.AlignVCenter)

        self._pan_left_btn = QPushButton()
        self._pan_left_btn.setIcon(make_vec_icon("chev-left", tc("icon_muted"), 11))
        self._pan_left_btn.setIconSize(QSize(11, 11))
        self._pan_left_btn.setFixedSize(20, 46)
        self._pan_left_btn.setProperty("iconBtn", True)
        self._pan_left_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self._pan_left_btn.setToolTip("向左滚动时间轴")
        self._pan_left_btn.clicked.connect(lambda: self.sd_timeline.pan_by_fraction(-0.4))
        sd_main.addWidget(self._pan_left_btn, alignment=Qt.AlignmentFlag.AlignVCenter)

        self.sd_timeline = SDTimelineWidget(self.sd_panel)
        self.sd_timeline.setFixedHeight(52)
        self.sd_timeline.setToolTip("点击跳转 · 拖动指针快寻 · 拖动空白平移 · 滚轮缩放")
        self.sd_timeline.seek_requested.connect(self._on_sd_seek_clicked)
        self.sd_timeline.zoom_changed.connect(lambda _s: self.sd_zoom_lbl.setText(self.sd_timeline.zoom_label()))
        sd_main.addWidget(self.sd_timeline, stretch=1)

        self._pan_right_btn = QPushButton()
        self._pan_right_btn.setIcon(make_vec_icon("chev-right", tc("icon_muted"), 11))
        self._pan_right_btn.setIconSize(QSize(11, 11))
        self._pan_right_btn.setFixedSize(20, 46)
        self._pan_right_btn.setProperty("iconBtn", True)
        self._pan_right_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self._pan_right_btn.setToolTip("向右滚动时间轴")
        self._pan_right_btn.clicked.connect(lambda: self.sd_timeline.pan_by_fraction(0.4))
        sd_main.addWidget(self._pan_right_btn, alignment=Qt.AlignmentFlag.AlignVCenter)

        lay.addWidget(self.sd_panel, stretch=1)

        # --- Cloud / Local Events Panel ---
        self.clips_panel = QWidget(self)
        self.clips_panel.setObjectName("transparentHost")
        self.clips_panel.setStyleSheet("QWidget#transparentHost { background: transparent; }")
        self.clips_panel.setVisible(False)
        cpl = QVBoxLayout(self.clips_panel)
        cpl.setContentsMargins(0, 0, 0, 0)
        cpl.setSpacing(0)

        self.timeline = Timeline24hWidget(self.clips_panel)
        self.timeline.clip_clicked.connect(self.play_requested.emit)
        cpl.addWidget(self.timeline)

        self.scroll = QScrollArea(self.clips_panel)
        self.scroll.setWidgetResizable(True)
        self.scroll.setHorizontalScrollBarPolicy(Qt.ScrollBarPolicy.ScrollBarAsNeeded)
        self.scroll.setVerticalScrollBarPolicy(Qt.ScrollBarPolicy.ScrollBarAlwaysOff)
        self.cards_host = QWidget()
        self.cards_host.setObjectName("transparentHost")
        self.cards_host.setStyleSheet("QWidget#transparentHost { background: transparent; }")
        self.cards_layout = QHBoxLayout(self.cards_host)
        self.cards_layout.setContentsMargins(12, 6, 12, 10)
        self.cards_layout.setSpacing(8)
        self.cards_layout.addStretch()
        self.scroll.setWidget(self.cards_host)
        cpl.addWidget(self.scroll, stretch=1)
        lay.addWidget(self.clips_panel, stretch=1)

    def _style_sd_play_btn(self) -> None:
        is_dark = CURRENT_THEME == "dark"
        bg = "#f3f4f6" if is_dark else "#1c1d20"
        hov = "#ffffff" if is_dark else "#2d2f35"
        fg = "#18191c" if is_dark else "#ffffff"
        self.sd_play_btn.setStyleSheet(
            f"QPushButton{{background:{bg};border:none;border-radius:17px;padding:0px;}}"
            f"QPushButton:hover{{background:{hov};}}"
        )
        self.sd_play_btn.setIcon(make_vec_icon("play" if self._sd_paused else "pause", fg, 13))
        self.sd_play_btn.setIconSize(QSize(13, 13))

    def _style_sd_ptz_btn(self, active: Optional[bool] = None) -> None:
        if active is not None:
            self._ptz_active = bool(active)
        is_dark = CURRENT_THEME == "dark"
        if self._ptz_active:
            bg = tc("accent")
            hov = "#7ba6ff" if is_dark else "#4f7cf2"
            bd = tc("accent")
            fg = "#ffffff"
        else:
            bg = "rgba(255,255,255,0.06)" if is_dark else "rgba(28,29,32,0.06)"
            hov = "rgba(255,255,255,0.12)" if is_dark else "rgba(28,29,32,0.12)"
            bd = tc("line_strong")
            fg = tc("icon")
        self.sd_ptz_btn.setStyleSheet(
            f"QPushButton{{background:{bg};border:1px solid {bd};border-radius:16px;padding:0px;}}"
            f"QPushButton:hover{{background:{hov};}}"
        )
        self.sd_ptz_btn.setIcon(make_vec_icon("ptz", fg, 14))
        self.sd_ptz_btn.setIconSize(QSize(14, 14))
        self.sd_ptz_btn.setToolTip("关闭云台摇杆 (Esc)" if self._ptz_active else "打开云台摇杆")

    def _apply_source_layout(self) -> None:
        is_sd = self.source == "sd"
        self.setFixedHeight(self.COMPACT_SD_HEIGHT if is_sd else self.EXPANDED_CLIPS_HEIGHT)
        self.btn_sd.setProperty("active", is_sd)
        self.btn_cloud.setProperty("active", self.source == "cloud")
        self.btn_local.setProperty("active", self.source == "local")
        for b in (self.btn_sd, self.btn_cloud, self.btn_local):
            b.style().unpolish(b)
            b.style().polish(b)
        self.cam_combo.setVisible(self.source in ("sd", "cloud"))
        self._sd_head_controls.setVisible(is_sd)
        self._sd_zoom_host.setVisible(is_sd)
        self.range_combo.setVisible(self.source == "cloud")
        self.count_lbl.setVisible(not is_sd)
        self.open_dir_btn.setVisible(self.source == "local")
        self.sd_panel.setVisible(is_sd)
        self.clips_panel.setVisible(not is_sd)

    def current_sid(self) -> str:
        return str(self.cam_combo.currentData() or "")

    def select_camera(self, sid: str, switch_to_sd: bool = True) -> None:
        if switch_to_sd and self.source != "sd":
            self.source = "sd"
            self._apply_source_layout()
        idx = self.cam_combo.findData(sid)
        if idx >= 0:
            self.cam_combo.blockSignals(True)
            self.cam_combo.setCurrentIndex(idx)
            self.cam_combo.blockSignals(False)

    def _sync_speed_buttons(self) -> None:
        for rate, btn in self._sd_speed_btns.items():
            btn.setProperty("active", rate == self._sd_speed)
            btn.style().unpolish(btn)
            btn.style().polish(btn)

    def set_sd_state(
        self,
        is_playback: bool,
        ts: int = 0,
        speed: Optional[int] = None,
        paused: Optional[bool] = None,
        muted: Optional[bool] = None,
    ) -> None:
        was_playback = self._sd_is_playback
        self._sd_is_playback = bool(is_playback)
        if speed is not None and speed in PLAYBACK_SPEEDS:
            self._sd_speed = speed
        elif was_playback and not self._sd_is_playback:
            self._sd_speed = 1
        if paused is not None:
            self._sd_paused = bool(paused)
            self._style_sd_play_btn()
        if muted is not None:
            self._sd_muted = bool(muted)
        self._sync_speed_buttons()

        self.sd_live_btn.setProperty("active", not self._sd_is_playback)
        self.sd_live_btn.style().unpolish(self.sd_live_btn)
        self.sd_live_btn.style().polish(self.sd_live_btn)

        if self._sd_is_playback and ts > 1_000_000_000:
            self._sd_current_ts = int(ts)
            day_of_ts = time.strftime("%Y-%m-%d", time.localtime(ts))
            if day_of_ts in self._sd_day_btns and day_of_ts != self._sd_selected_day:
                self._select_sd_day(day_of_ts)
            self.sd_timeline.set_playhead(float(ts), is_live=False, auto_follow=True)
            spd_tag = f" · {self._sd_speed}×" if self._sd_speed > 1 else ""
            self.sd_clock_lbl.setText(time.strftime("%Y/%m/%d %H:%M:%S", time.localtime(ts)) + spd_tag)
            self.sd_clock_lbl.setStyleSheet(
                f"background:{tc('accent')};color:#ffffff;border:1px solid {tc('accent')};"
                f"border-radius:4px;padding:1px 7px;font-size:10.5px;font-weight:700;font-family:{_MONO_FONT};"
            )
        elif not self._sd_is_playback:
            self._sd_current_ts = 0
            now_ts = time.time()
            self.sd_timeline.set_playhead(now_ts, is_live=True, auto_follow=False)
            self.sd_clock_lbl.setText("实时直播")
            self.sd_clock_lbl.setStyleSheet(
                f"background:{tc('live_badge_bg')};color:{tc('live_badge_fg')};border:1px solid {tc('live_badge_border')};"
                f"border-radius:4px;padding:1px 7px;font-size:10.5px;font-weight:600;font-family:{_MONO_FONT};"
            )

    def set_cameras(self, cams: List[Dict[str, Any]]) -> None:
        prev_sid = str(self.cam_combo.currentData() or "")
        self.cam_combo.blockSignals(True)
        self.cam_combo.clear()
        for c in cams:
            self.cam_combo.addItem(c.get("name", c["stream_id"]), c["stream_id"])
        if prev_sid:
            idx = self.cam_combo.findData(prev_sid)
            if idx >= 0:
                self.cam_combo.setCurrentIndex(idx)
        self.cam_combo.blockSignals(False)

    def selected_hours(self) -> int:
        return int(self.range_combo.currentData() or 72)

    def _switch_source(self, src: str) -> None:
        self.source = src
        self._apply_source_layout()
        self.refresh_current()

    def _on_cam_changed(self) -> None:
        sid = self.current_sid()
        if self.source == "sd" and sid:
            self.sd_cam_changed.emit(sid)
        if self.source in ("sd", "cloud"):
            self.refresh_current()

    def _open_rec_dir(self) -> None:
        _, rec_dir, _ = backend.get_media_dirs()
        rec_dir.mkdir(parents=True, exist_ok=True)
        if IS_WIN:
            os.startfile(str(rec_dir))  # type: ignore[attr-defined]
        else:
            webbrowser.open(rec_dir.as_uri())

    def _on_sd_seek_clicked(self, ts: int) -> None:
        sid = self.current_sid()
        if sid and ts > 0:
            self._sd_current_ts = int(ts)
            self.sd_seek_requested.emit(sid, int(ts), self._sd_speed)

    def _on_live_clicked(self) -> None:
        sid = self.current_sid()
        if sid:
            self._sd_speed = 1
            self._sync_speed_buttons()
            self.sd_live_requested.emit(sid)

    def _on_sd_pause_clicked(self) -> None:
        sid = self.current_sid()
        if not sid:
            return
        self._sd_paused = not self._sd_paused
        self._style_sd_play_btn()
        self.sd_pause_toggled.emit(sid, self._sd_paused)

    def _set_sd_speed(self, speed: int) -> None:
        new_speed = int(speed) if speed in PLAYBACK_SPEEDS else 1
        self._sd_speed = new_speed
        self._sync_speed_buttons()
        sid = self.current_sid()
        if sid and self._sd_current_ts > 1_000_000_000:
            self.sd_seek_requested.emit(sid, self._sd_current_ts, self._sd_speed)
        elif new_speed > 1:
            self.status_hint.emit(f"已选 {new_speed}× 倍速，点击时间轴即可按 {new_speed}× 回看")
        else:
            self.status_hint.emit("已选 1× 正常倍速")

    def _jump_adjacent_event(self, direction: int) -> None:
        sid = self.current_sid()
        if not sid:
            return
        ref_ts = float(self._sd_current_ts) if self._sd_current_ts > 1_000_000_000 else time.time()
        nxt = self.sd_timeline.find_adjacent_event(ref_ts, direction)
        if nxt:
            self._sd_current_ts = int(nxt)
            self.sd_seek_requested.emit(sid, int(nxt), self._sd_speed)

    def step_sd_seconds(self, delta: int) -> Optional[int]:
        sid = self.current_sid()
        if not sid or not self.sd_timeline.day_segments:
            return None
        if self._sd_current_ts > 1_000_000_000:
            base = int(self._sd_current_ts)
        else:
            base = int(self.sd_timeline.day_segments[-1]["start"])
        raw = max(self.sd_timeline.day_start, min(self.sd_timeline.day_end - 1, base + int(delta)))
        target = self.sd_timeline.snap_to_recorded(raw)
        if target is None:
            target = raw
        self._sd_current_ts = int(target)
        self.sd_timeline.set_playhead(float(target), is_live=False, auto_follow=True)
        self.sd_seek_requested.emit(sid, int(target), self._sd_speed)
        return int(target)

    def jump_to_time_str(self, text: str) -> Optional[int]:
        sid = self.current_sid()
        if not sid:
            return None
        raw_txt = str(text or "").strip().replace("：", ":")
        parts = [p for p in raw_txt.split(":") if p != ""]
        if len(parts) not in (2, 3):
            self.status_hint.emit("请输入 HH:MM:SS 或 HH:MM 格式时间")
            return None
        try:
            hh = int(parts[0])
            mm = int(parts[1])
            ss = int(parts[2]) if len(parts) == 3 else 0
        except ValueError:
            self.status_hint.emit("时间格式无效，请输入如 14:25:30")
            return None
        if not (0 <= hh <= 23 and 0 <= mm <= 59 and 0 <= ss <= 59):
            self.status_hint.emit("时间超出范围（00:00:00 – 23:59:59）")
            return None
        raw_ts = self.sd_timeline.day_start + hh * 3600 + mm * 60 + ss
        target = self.sd_timeline.snap_to_recorded(raw_ts)
        if target is None:
            self.status_hint.emit("该时间点附近没有 SD 卡录像")
            return None
        self._sd_current_ts = int(target)
        self.sd_timeline.view_center = float(target)
        self.sd_timeline._clamp_view()
        self.sd_timeline.set_playhead(float(target), is_live=False, auto_follow=False)
        self.sd_seek_requested.emit(sid, int(target), self._sd_speed)
        return int(target)

    def _open_exact_time_jump(self) -> None:
        if self.source != "sd":
            return
        cur = self._sd_current_ts if self._sd_current_ts > 1_000_000_000 else int(self.sd_timeline.view_center)
        default_str = time.strftime("%H:%M:%S", time.localtime(cur))
        val, ok = QInputDialog.getText(
            self,
            "精确时间跳转",
            f"输入 {self._sd_selected_day or self.sd_timeline.day_str} 的目标时间（HH:MM:SS）：",
            text=default_str,
        )
        if ok and val.strip():
            self.jump_to_time_str(val)

    def _step_sd_day(self, delta: int) -> None:
        if not self._sd_days or self._sd_selected_day not in self._sd_days:
            return
        idx = self._sd_days.index(self._sd_selected_day) + delta
        if 0 <= idx < len(self._sd_days):
            self._select_sd_day(self._sd_days[idx])

    def set_sd_loading(self, msg: str = "正在加载录像…") -> None:
        self.count_lbl.setText("加载中…")
        self.sd_timeline.set_loading(msg)

    def set_sd_timeline(self, data: Optional[Dict[str, Any]], err_msg: str = "") -> None:
        while self.sd_days_lay.count():
            it = self.sd_days_lay.takeAt(0)
            if it.widget():
                it.widget().deleteLater()
        self._sd_day_btns.clear()

        if err_msg:
            self.count_lbl.setText("读取失败")
            self.sd_timeline.set_loading(f"SD 卡时间轴不可用：{err_msg}")
            return

        segs = list((data or {}).get("segments") or [])
        days = list((data or {}).get("days") or [])
        raw_cnt = int((data or {}).get("raw_count") or len(segs))
        self._sd_days = days

        if not segs or not days:
            self.count_lbl.setText("无 SD 卡录像")
            self.sd_timeline.set_loading("该设备未检测到 SD 卡录像（可切换「云端事件」查看）")
            return

        self._rebuild_sd_day_buttons(days[-1])
        self.count_lbl.setText(f"{len(days)} 天 · {raw_cnt} 分钟")
        self._select_sd_day(days[-1], segs=segs)
        if not self._sd_is_playback:
            self.sd_timeline.set_playhead(time.time(), is_live=True, auto_follow=False)

    def _rebuild_sd_day_buttons(self, focus_day: str) -> None:
        while self.sd_days_lay.count():
            it = self.sd_days_lay.takeAt(0)
            if it.widget():
                it.widget().deleteLater()
        self._sd_day_btns.clear()
        days = self._sd_days
        if not days:
            return
        max_pills = 3
        if len(days) <= max_pills:
            visible_days = days
        else:
            idx = days.index(focus_day) if focus_day in days else len(days) - 1
            start = max(0, min(len(days) - max_pills, idx - 1))
            visible_days = days[start : start + max_pills]
        for d in visible_days:
            short = d[5:].replace("-", "/") if len(d) >= 10 else d
            b = QPushButton(short)
            b.setProperty("dayTab", True)
            b.setProperty("active", d == focus_day)
            b.setMinimumWidth(44)
            b.setFocusPolicy(Qt.FocusPolicy.NoFocus)
            b.clicked.connect(lambda _=False, day=d: self._select_sd_day(day))
            self._sd_day_btns[d] = b
            self.sd_days_lay.addWidget(b)

    def _select_sd_day(self, day_str: str, segs: Optional[List[Dict[str, Any]]] = None) -> None:
        self._sd_selected_day = day_str
        if day_str not in self._sd_day_btns and day_str in self._sd_days:
            self._rebuild_sd_day_buttons(day_str)
        for d, b in self._sd_day_btns.items():
            b.setProperty("active", d == day_str)
            b.style().unpolish(b)
            b.style().polish(b)
        if segs is not None:
            self.sd_timeline.set_segments(segs, day_str=day_str)
        else:
            self.sd_timeline.set_day(day_str)
        self.sd_zoom_lbl.setText(self.sd_timeline.zoom_label())

    def refresh_current(self) -> None:
        if self.source == "local":
            self.refresh_local()
        elif self.source == "sd":
            sid = self.current_sid()
            if sid:
                self.set_sd_loading()
                self.sd_refresh_requested.emit(sid)
        else:
            sid = self.current_sid()
            if sid:
                self.count_lbl.setText("加载中…")
                self.cloud_refresh_requested.emit(sid)

    def refresh_local(self) -> None:
        _, rec_dir, _ = backend.get_media_dirs()
        items: List[Dict[str, Any]] = []
        if rec_dir.exists():
            for p in rec_dir.iterdir():
                if p.is_file() and p.suffix.lower() in (".mkv", ".mp4", ".mov"):
                    st = p.stat()
                    items.append({
                        "id": str(p),
                        "name": p.name,
                        "path": str(p),
                        "ts": st.st_mtime,
                        "size_mb": st.st_size / (1024 * 1024),
                        "is_cloud": False,
                    })
        items.sort(key=lambda x: x["ts"], reverse=True)
        self.local_clips = items
        if self.source == "local":
            self._render_clips(items)

    def set_cloud_clips(self, clips: List[Dict[str, Any]]) -> None:
        self.cloud_clips = clips
        if self.source == "cloud":
            self._render_clips(clips)

    def refresh_theme(self) -> None:
        self._drawer_head.setStyleSheet(f"QWidget#drawerHead {{ background: transparent; border-bottom: 1px solid {tc('sep')}; }}")
        self.count_lbl.setStyleSheet(f"color:{tc('ink3')};font-size:10.5px;background:transparent;")
        self._ref_btn.setIcon(make_vec_icon("refresh", tc("icon_muted"), 12))
        self._close_btn.setIcon(make_vec_icon("close", tc("icon_muted"), 11))
        self._day_prev_btn.setIcon(make_vec_icon("chev-left", tc("icon_muted"), 11))
        self._day_next_btn.setIcon(make_vec_icon("chev-right", tc("icon_muted"), 11))
        self._pan_left_btn.setIcon(make_vec_icon("chev-left", tc("icon_muted"), 11))
        self._pan_right_btn.setIcon(make_vec_icon("chev-right", tc("icon_muted"), 11))
        self._z_out.setIcon(make_vec_icon("minus", tc("icon"), 11))
        self._z_in.setIcon(make_vec_icon("plus", tc("icon"), 11))
        self._style_sd_play_btn()
        self._style_sd_ptz_btn()
        self.sd_zoom_lbl.setStyleSheet(f"color:{tc('ink2')};font-size:10px;background:transparent;")
        self._sync_speed_buttons()
        if not self._sd_is_playback:
            self.sd_clock_lbl.setStyleSheet(
                f"background:{tc('live_badge_bg')};color:{tc('live_badge_fg')};border:1px solid {tc('live_badge_border')};"
                f"border-radius:4px;padding:1px 7px;font-size:10.5px;font-weight:600;font-family:{_MONO_FONT};"
            )
        self.sd_timeline.update()
        self.timeline.update()
        self.update()
        if self.source == "cloud":
            self._render_clips(self.cloud_clips)
        elif self.source == "local":
            self._render_clips(self.local_clips)

    def _render_clips(self, clips: List[Dict[str, Any]]) -> None:
        self.count_lbl.setText(f"{len(clips)} 条")
        self.timeline.set_clips(clips, self.selected_id)
        while self.cards_layout.count() > 1:
            it = self.cards_layout.takeAt(0)
            w = it.widget()
            if w:
                w.hide()
                w.setParent(None)
                w.deleteLater()

        if not clips:
            msg = "所选时间段暂无云端事件" if self.source == "cloud" else "暂无本地录像"
            lbl = QLabel(msg)
            lbl.setStyleSheet(f"color:{tc('ink3')};font-size:11.5px;padding:12px;background:transparent;")
            self.cards_layout.insertWidget(0, lbl)
            return

        for clip in clips[:40]:
            card = QFrame()
            card.setFixedSize(176, 82)
            card.setCursor(Qt.CursorShape.PointingHandCursor)
            card.setStyleSheet(
                f"QFrame{{background:{tc('card')};border:1px solid {tc('line_strong')};border-radius:7px;}}"
                f"QFrame:hover{{background:{tc('card_hover')};border-color:{tc('ink2')};}}"
            )
            card.mousePressEvent = lambda _ev, c=clip: self.play_requested.emit(c)
            cl = QVBoxLayout(card)
            cl.setContentsMargins(9, 7, 9, 7)
            cl.setSpacing(3)

            top = QHBoxLayout()
            tag = "云端" if clip.get("is_cloud") else "本地"
            tag_col = tc("tl24_cloud") if clip.get("is_cloud") else tc("ink2")
            tl = QLabel(tag)
            tl.setStyleSheet(f"color:{tag_col};font-size:10px;font-weight:600;border:none;background:transparent;")
            top.addWidget(tl)
            top.addStretch()
            sz = f"{clip.get('duration', 0)}s" if clip.get("is_cloud") else f"{clip.get('size_mb', 0):.1f} MB"
            sl = QLabel(sz)
            sl.setStyleSheet(f"color:{tc('ink3')};font-size:9.5px;border:none;background:transparent;")
            top.addWidget(sl)
            cl.addLayout(top)

            nl = QLabel(clip.get("name", ""))
            nl.setStyleSheet(f"color:{tc('ink')};font-size:11px;font-weight:500;border:none;background:transparent;")
            nl.setWordWrap(False)
            cl.addWidget(nl)

            dt = QLabel(time.strftime("%m-%d %H:%M:%S", time.localtime(clip.get("ts", 0))))
            dt.setStyleSheet(f"color:{tc('ink3')};font-size:9.5px;border:none;background:transparent;")
            cl.addWidget(dt)

            self.cards_layout.insertWidget(self.cards_layout.count() - 1, card)


def _apply_win_dark_titlebar(hwnd: int, dark: Optional[bool] = None) -> None:
    """Sync native Windows 10/11 DWM titlebar with current dark / light CamDeck theme."""
    if not IS_WIN or not hwnd:
        return
    is_dark = (CURRENT_THEME == "dark") if dark is None else bool(dark)
    try:
        import ctypes
        dwm = ctypes.windll.dwmapi
        val = ctypes.c_int(1 if is_dark else 0)
        # 20 = Win10 20H1+ / Win11 DWMWA_USE_IMMERSIVE_DARK_MODE; 19 = Win10 1903/1909 fallback
        for attr in (20, 19):
            dwm.DwmSetWindowAttribute(ctypes.c_void_p(hwnd), ctypes.c_uint(attr), ctypes.byref(val), ctypes.sizeof(val))
        # Win11 exact caption & text color (COLORREF 0x00BBGGRR): #25262b dark / #ffffff light
        cap_color = ctypes.c_int(0x002B2625 if is_dark else 0x00FFFFFF)
        txt_color = ctypes.c_int(0x00F6F4F3 if is_dark else 0x00201D1C)
        dwm.DwmSetWindowAttribute(ctypes.c_void_p(hwnd), ctypes.c_uint(35), ctypes.byref(cap_color), ctypes.sizeof(cap_color))
        dwm.DwmSetWindowAttribute(ctypes.c_void_p(hwnd), ctypes.c_uint(36), ctypes.byref(txt_color), ctypes.sizeof(txt_color))
    except Exception:
        pass


class AnimatedStageWidget(QWidget):
    """Zero-reparent video stage: tiles stay permanently parented here so Win32 HWNDs
    never recreate and libmpv never reconnects during 60fps animated layout/primary swaps."""

    def __init__(self, on_resized: Callable[[], None], parent: Optional[QWidget] = None) -> None:
        super().__init__(parent)
        self._on_resized = on_resized
        self.setObjectName("videoStage")
        self.setAttribute(Qt.WidgetAttribute.WA_StyledBackground, True)
        self.setAutoFillBackground(True)
        self.refresh_theme()

    def refresh_theme(self) -> None:
        self.setStyleSheet(f"QWidget#videoStage {{ background-color:{tc('page')}; }}")
        self.update()

    def paintEvent(self, event: Any) -> None:
        p = QPainter(self)
        _paint_fluted_bg(p, event.rect())
        p.end()

    def resizeEvent(self, event: Any) -> None:
        super().resizeEvent(event)
        self._on_resized()


class SettingsDialog(QDialog):
    """Dedicated minimalist Settings dialog for CamDeck (Theme + Media Folders + Display + Account)."""

    def __init__(self, main_win: "MainWindow") -> None:
        super().__init__(main_win)
        self._main = main_win
        self._orig_theme: str = main_win.theme
        self._chosen_theme: str = main_win.theme
        snap_dir, rec_dir, _ = backend.get_media_dirs()
        self._pending_snap_dir: Optional[str] = None
        self._pending_rec_dir: Optional[str] = None
        self._reset_media_dirs: bool = False
        self._cur_snap_path: Path = snap_dir
        self._cur_rec_path: Path = rec_dir

        self.setWindowTitle("CamDeck 设置")
        self.setMinimumWidth(540)
        self.setModal(True)

        root = QVBoxLayout(self)
        root.setContentsMargins(18, 14, 18, 14)
        root.setSpacing(8)

        self._hdr = QLabel("设置")
        self._hdr.setStyleSheet(f"font-size:16px;font-weight:600;color:{tc('ink')};background:transparent;")
        root.addWidget(self._hdr)

        self._card_titles: List[QLabel] = []

        def _make_card(title: str) -> tuple[QFrame, QVBoxLayout]:
            card = QFrame()
            card.setObjectName("settingsCard")
            lay = QVBoxLayout(card)
            lay.setContentsMargins(14, 9, 14, 9)
            lay.setSpacing(6)
            tl = QLabel(title)
            tl.setStyleSheet(f"font-size:11px;font-weight:600;color:{tc('ink3')};background:transparent;")
            self._card_titles.append(tl)
            lay.addWidget(tl)
            return card, lay

        # 1. Appearance / Skin (Dark & Light live switcher)
        c_theme, l_theme = _make_card("外观皮肤")
        r_th = QHBoxLayout()
        r_th.setSpacing(8)
        th_lbl = QLabel("界面主题")
        th_lbl.setStyleSheet("background:transparent;")
        r_th.addWidget(th_lbl)
        r_th.addStretch()

        th_group = QFrame()
        th_group.setObjectName("segGroup")
        tgl = QHBoxLayout(th_group)
        tgl.setContentsMargins(3, 3, 3, 3)
        tgl.setSpacing(3)

        self.btn_theme_dark = QPushButton("深色皮肤")
        self.btn_theme_dark.setProperty("seg", True)
        self.btn_theme_dark.setProperty("active", self._chosen_theme == "dark")
        self.btn_theme_dark.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.btn_theme_dark.clicked.connect(lambda: self._preview_theme("dark"))
        tgl.addWidget(self.btn_theme_dark)

        self.btn_theme_light = QPushButton("浅色皮肤")
        self.btn_theme_light.setProperty("seg", True)
        self.btn_theme_light.setProperty("active", self._chosen_theme == "light")
        self.btn_theme_light.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        self.btn_theme_light.clicked.connect(lambda: self._preview_theme("light"))
        tgl.addWidget(self.btn_theme_light)

        r_th.addWidget(th_group)
        l_theme.addLayout(r_th)
        root.addWidget(c_theme)

        # 2. Storage & Media (Independent Snapshot & Recording folder pickers)
        c_media, l_media = _make_card("截图与录屏保存文件夹")

        r_snap = QHBoxLayout()
        r_snap.setSpacing(6)
        sl_lbl = QLabel("截图目录")
        sl_lbl.setFixedWidth(56)
        sl_lbl.setStyleSheet("background:transparent;")
        r_snap.addWidget(sl_lbl)
        self.snap_edit = QLineEdit(str(self._cur_snap_path))
        self.snap_edit.setReadOnly(True)
        self.snap_edit.setFocusPolicy(Qt.FocusPolicy.ClickFocus)
        self.snap_edit.setToolTip(str(self._cur_snap_path))
        r_snap.addWidget(self.snap_edit, stretch=1)
        btn_snap_pick = QPushButton("更改…")
        btn_snap_pick.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        btn_snap_pick.clicked.connect(self._pick_snap_dir)
        r_snap.addWidget(btn_snap_pick)
        btn_snap_open = QPushButton("打开")
        btn_snap_open.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        btn_snap_open.clicked.connect(lambda: self._open_dir(self._cur_snap_path))
        r_snap.addWidget(btn_snap_open)
        l_media.addLayout(r_snap)

        r_rec = QHBoxLayout()
        r_rec.setSpacing(6)
        rl_lbl = QLabel("录屏目录")
        rl_lbl.setFixedWidth(56)
        rl_lbl.setStyleSheet("background:transparent;")
        r_rec.addWidget(rl_lbl)
        self.rec_edit = QLineEdit(str(self._cur_rec_path))
        self.rec_edit.setReadOnly(True)
        self.rec_edit.setFocusPolicy(Qt.FocusPolicy.ClickFocus)
        self.rec_edit.setToolTip(str(self._cur_rec_path))
        r_rec.addWidget(self.rec_edit, stretch=1)
        btn_rec_pick = QPushButton("更改…")
        btn_rec_pick.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        btn_rec_pick.clicked.connect(self._pick_rec_dir)
        r_rec.addWidget(btn_rec_pick)
        btn_rec_open = QPushButton("打开")
        btn_rec_open.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        btn_rec_open.clicked.connect(lambda: self._open_dir(self._cur_rec_path))
        r_rec.addWidget(btn_rec_open)
        l_media.addLayout(r_rec)

        r_med_foot = QHBoxLayout()
        btn_reset_dirs = QPushButton("恢复默认文件夹")
        btn_reset_dirs.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        btn_reset_dirs.clicked.connect(self._reset_dirs)
        r_med_foot.addWidget(btn_reset_dirs)
        btn_log_dir = QPushButton("打开日志目录")
        btn_log_dir.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        btn_log_dir.clicked.connect(lambda: self._open_dir(backend.LOG_DIR))
        r_med_foot.addWidget(btn_log_dir)
        r_med_foot.addStretch()
        l_media.addLayout(r_med_foot)
        root.addWidget(c_media)

        # 3. Account & Cloud
        c_acc, l_acc = _make_card("账号与设备")
        r_acc = QHBoxLayout()
        lbl_acc = QLabel("当前账号")
        lbl_acc.setStyleSheet("background:transparent;")
        r_acc.addWidget(lbl_acc)
        self.acc_combo = TactileComboBox()
        for i in range(main_win.account_combo.count()):
            self.acc_combo.addItem(main_win.account_combo.itemText(i), main_win.account_combo.itemData(i))
        self.acc_combo.setCurrentIndex(main_win.account_combo.currentIndex())
        r_acc.addWidget(self.acc_combo, stretch=1)
        lbl_reg = QLabel("地区")
        lbl_reg.setStyleSheet("background:transparent;")
        r_acc.addWidget(lbl_reg)
        self.reg_combo = TactileComboBox()
        for code, lbl in [
            ("cn", "中国大陆 (CN)"),
            ("sg", "新加坡 (SG)"),
            ("de", "欧洲 (DE)"),
            ("us", "美国 (US)"),
            ("i2", "印度 (IN)"),
            ("ru", "俄罗斯 (RU)"),
        ]:
            self.reg_combo.addItem(lbl, code)
        ridx = self.reg_combo.findData(main_win.region)
        if ridx >= 0:
            self.reg_combo.setCurrentIndex(ridx)
        r_acc.addWidget(self.reg_combo)
        l_acc.addLayout(r_acc)

        r_acc_btns = QHBoxLayout()
        btn_qr = QPushButton("扫码添加 / 切换小米账号")
        btn_qr.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        btn_qr.clicked.connect(lambda: (self.accept(), main_win.open_login_dialog()))
        btn_ref = QPushButton("刷新设备列表")
        btn_ref.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        btn_ref.clicked.connect(lambda: (self._apply_account(), main_win._save_prefs(), main_win.load_cameras()))
        r_acc_btns.addWidget(btn_qr)
        r_acc_btns.addWidget(btn_ref)
        l_acc.addLayout(r_acc_btns)
        root.addWidget(c_acc)

        # 4. Display & Animation
        c_disp, l_disp = _make_card("画面与交互动效")
        r_fit = QHBoxLayout()
        lbl_fit = QLabel("画面填充模式")
        lbl_fit.setStyleSheet("background:transparent;")
        r_fit.addWidget(lbl_fit)
        self.fit_combo = TactileComboBox()
        self.fit_combo.setMinimumHeight(30)
        for mode, lbl in [("fill", "铺满（无黑边）"), ("fit", "完整 16:9"), ("stretch", "拉伸")]:
            self.fit_combo.addItem(lbl, mode)
        fidx = self.fit_combo.findData(main_win.fit_mode)
        if fidx >= 0:
            self.fit_combo.setCurrentIndex(fidx)
        r_fit.addWidget(self.fit_combo, stretch=1)
        l_disp.addLayout(r_fit)

        self.anim_chk = TactilePillSwitch("开启切换布局动画")
        self.anim_chk.setChecked(main_win.smooth_anim)
        l_disp.addWidget(self.anim_chk)

        self.smart_chk = TactilePillSwitch("省流模式（主屏超清，副屏流畅）")
        self.smart_chk.setChecked(main_win.smart_quality)
        l_disp.addWidget(self.smart_chk)

        self.autoplay_chk = TactilePillSwitch("启动时自动播放全部画面（关闭则默认待机）")
        self.autoplay_chk.setChecked(main_win.auto_play_on_start)
        l_disp.addWidget(self.autoplay_chk)

        self.sharp_chk = TactilePillSwitch("高质量画面缩放（关闭则原画直出、最省 GPU）")
        self.sharp_chk.setChecked(main_win.sharp_scaling)
        l_disp.addWidget(self.sharp_chk)
        root.addWidget(c_disp)

        # 5. Engine Diagnostics & About
        c_diag, l_diag = _make_card("服务与关于")
        r_dg = QHBoxLayout()
        btn_go2 = QPushButton("运行状态")
        btn_go2.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        btn_go2.clicked.connect(lambda: webbrowser.open(f"http://127.0.0.1:{backend.GO2RTC_PORT}"))
        r_dg.addWidget(btn_go2)

        r_dg.addStretch()
        self._ver_lbl = QLabel(f"CamDeck v{DISPLAY_VERSION} ({_ARCH_LABEL})")
        self._ver_lbl.setStyleSheet(f"color:{tc('ink3')};font-size:11px;font-family:{_MONO_FONT};background:transparent;")
        r_dg.addWidget(self._ver_lbl)
        l_diag.addLayout(r_dg)
        root.addWidget(c_diag)

        self._shortcut_hint = QLabel("快捷键：S 侧栏 · H 沉浸 · Ctrl+R 回看 · F11 全屏 · Ctrl+滚轮 定点缩放 · Ctrl+拖动 调整画面顺序 · 双击放大")
        self._shortcut_hint.setStyleSheet(f"color:{tc('ink3')};font-size:10.5px;background:transparent;padding:2px 2px 0 2px;")
        self._shortcut_hint.setWordWrap(True)
        root.addWidget(self._shortcut_hint)

        root.addStretch()

        foot = QHBoxLayout()
        foot.addStretch()
        btn_cancel = QPushButton("取消")
        btn_cancel.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        btn_cancel.clicked.connect(self._cancel_and_close)
        btn_save = QPushButton("保存设置")
        btn_save.setProperty("primary", True)
        btn_save.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        btn_save.clicked.connect(self._save_and_close)
        foot.addWidget(btn_cancel)
        foot.addWidget(btn_save)
        root.addLayout(foot)
        self.adjustSize()
        self.resize(max(540, self.width()), max(680, self.sizeHint().height() + 12))

    def _preview_theme(self, theme: str) -> None:
        self._chosen_theme = theme
        self.btn_theme_dark.setProperty("active", theme == "dark")
        self.btn_theme_light.setProperty("active", theme == "light")
        for b in (self.btn_theme_dark, self.btn_theme_light):
            b.style().unpolish(b)
            b.style().polish(b)
        self._main.apply_theme(theme, save=False, notify=False)
        self._hdr.setStyleSheet(f"font-size:16px;font-weight:600;color:{tc('ink')};background:transparent;")
        for tl in self._card_titles:
            tl.setStyleSheet(f"font-size:11px;font-weight:600;color:{tc('ink3')};background:transparent;")
        if hasattr(self, "_shortcut_hint"):
            self._shortcut_hint.setStyleSheet(f"color:{tc('ink3')};font-size:10.5px;background:transparent;padding:2px 2px 0 2px;")
        if hasattr(self, "_ver_lbl"):
            self._ver_lbl.setStyleSheet(f"color:{tc('ink3')};font-size:11px;font-family:{_MONO_FONT};background:transparent;")
        if IS_WIN:
            _apply_win_dark_titlebar(int(self.winId()))
        for chk in (self.anim_chk, self.smart_chk, self.autoplay_chk, self.sharp_chk):
            chk.update()
        self.update()

    def _pick_snap_dir(self) -> None:
        picked = QFileDialog.getExistingDirectory(self, "选择截图保存文件夹", str(self._cur_snap_path))
        if picked:
            self._reset_media_dirs = False
            self._pending_snap_dir = picked
            self._cur_snap_path = Path(picked)
            self.snap_edit.setText(picked)
            self.snap_edit.setToolTip(picked)

    def _pick_rec_dir(self) -> None:
        picked = QFileDialog.getExistingDirectory(self, "选择录屏保存文件夹", str(self._cur_rec_path))
        if picked:
            self._reset_media_dirs = False
            self._pending_rec_dir = picked
            self._cur_rec_path = Path(picked)
            self.rec_edit.setText(picked)
            self.rec_edit.setToolTip(picked)

    def _reset_dirs(self) -> None:
        self._reset_media_dirs = True
        self._pending_snap_dir = None
        self._pending_rec_dir = None
        self._cur_snap_path = backend.DEFAULT_SNAPSHOT_DIR
        self._cur_rec_path = backend.DEFAULT_RECORDING_DIR
        self.snap_edit.setText(str(self._cur_snap_path))
        self.snap_edit.setToolTip(str(self._cur_snap_path))
        self.rec_edit.setText(str(self._cur_rec_path))
        self.rec_edit.setToolTip(str(self._cur_rec_path))

    def _cancel_and_close(self) -> None:
        if self._chosen_theme != self._orig_theme:
            self._main.apply_theme(self._orig_theme, save=False, notify=False)
        self.reject()

    def reject(self) -> None:
        if self._chosen_theme != self._orig_theme:
            self._main.apply_theme(self._orig_theme, save=False, notify=False)
        super().reject()

    def showEvent(self, event: Any) -> None:
        super().showEvent(event)
        if IS_WIN:
            _apply_win_dark_titlebar(int(self.winId()))
        self.update()

    def paintEvent(self, event: Any) -> None:
        p = QPainter(self)
        _paint_fluted_bg(p, event.rect())
        p.end()

    def _open_dir(self, folder: Path) -> None:
        folder.mkdir(parents=True, exist_ok=True)
        if IS_WIN:
            os.startfile(str(folder))  # type: ignore[attr-defined]
        elif IS_MAC:
            subprocess.Popen(["open", str(folder)])

    def _apply_account(self) -> None:
        idx = self.acc_combo.currentIndex()
        if idx >= 0 and idx < self._main.account_combo.count():
            self._main.account_combo.setCurrentIndex(idx)
        reg = str(self.reg_combo.currentData() or "cn")
        ridx = self._main.region_combo.findData(reg)
        if ridx >= 0:
            self._main.region_combo.setCurrentIndex(ridx)
        self._main.region = reg

    def _apply_all(self) -> None:
        self._apply_account()
        if self._reset_media_dirs:
            backend.set_media_dirs(reset_default=True)
        elif self._pending_snap_dir is not None or self._pending_rec_dir is not None:
            backend.set_media_dirs(snapshot_dir=self._pending_snap_dir, recording_dir=self._pending_rec_dir)
        if self._main.playback_drawer.isVisible() and self._main.playback_drawer.source == "local":
            self._main.playback_drawer.refresh_local()

        new_fit = str(self.fit_combo.currentData() or "fill")
        if new_fit != self._main.fit_mode:
            self._main.fit_mode = new_fit
            for t in self._main.tile_map.values():
                t.set_fit_mode(new_fit)
        self._main.smooth_anim = bool(self.anim_chk.isChecked())
        self._main.auto_play_on_start = bool(self.autoplay_chk.isChecked())
        new_sharp = bool(self.sharp_chk.isChecked())
        if new_sharp != self._main.sharp_scaling:
            self._main.sharp_scaling = new_sharp
            for t in self._main.tile_map.values():
                t.set_sharp_scaling(new_sharp)
        new_smart = bool(self.smart_chk.isChecked())
        if new_smart != self._main.smart_quality:
            self._main.smart_quality = new_smart
            self._main._apply_smart_quality_to_active()
        self._orig_theme = self._chosen_theme
        self._main.apply_theme(self._chosen_theme, save=False, notify=False)
        self._main._sync_topbar()
        self._main._save_prefs()

    def _save_and_close(self) -> None:
        self._apply_all()
        self._main.toast("设置已保存")
        self.accept()


class DragTopBar(QFrame):
    """Frameless-compatible dark topbar: drag empty space to move window, double-click to maximize."""

    def __init__(self, owner: "MainWindow") -> None:
        super().__init__(owner)
        self._owner = owner

    def mousePressEvent(self, event: Any) -> None:
        if IS_WIN and event.button() == Qt.MouseButton.LeftButton:
            if self._owner._is_custom_maximized:
                gp = event_global_pos(event).toPoint()
                self._owner._toggle_custom_maximize()
                # Reposition restored window horizontally under cursor like native Windows Aero Drag
                w = self._owner.width()
                self._owner.move(max(0, gp.x() - w // 2), max(0, gp.y() - 18))
            wh = self._owner.windowHandle()
            if wh is not None:
                wh.startSystemMove()
                event.accept()
                return
        super().mousePressEvent(event)

    def mouseDoubleClickEvent(self, event: Any) -> None:
        if IS_WIN and event.button() == Qt.MouseButton.LeftButton:
            self._owner._toggle_custom_maximize()
            event.accept()
            return
        super().mouseDoubleClickEvent(event)




class MainWindow(QMainWindow):
    def __init__(self) -> None:
        super().__init__()
        self.setWindowTitle("CamDeck")
        self.resize(1400, 860)
        self.setMinimumSize(780, 480)
        self._dark_bar_applied = False
        self.window_mode: WindowMode = WindowMode.NORMAL
        self._pre_fullscreen_mode: WindowMode = WindowMode.NORMAL
        self._normal_geo: Optional[QRect] = None
        self._syncing_window_mode: bool = False
        self.boot_state: BootState = BootState.IDLE
        self._stream_reg_lock = threading.Lock()
        self._cloud_req_gen: int = 0
        self._sd_req_gen: int = 0
        self._sd_timeline_cache: Dict[str, Dict[str, Any]] = {}
        self._opening_clip: bool = False
        self._closing = False
        self._play_all_requested = False
        self._sd_control_gen: Dict[str, int] = {}
        self._sd_control_pending: Dict[str, tuple[int, str, int, int]] = {}
        self._sd_control_busy: set[str] = set()
        self._ptz_pending: Dict[str, str] = {}
        self._ptz_busy: set[str] = set()
        self._sd_positions: Dict[str, int] = {}
        self._sd_direct_sources: Dict[str, str] = {}
        self._use_direct_sd = IS_WIN
        self._sd_poll_busy = False
        self._sd_poll_timer = QTimer(self)
        self._sd_poll_timer.setInterval(700)
        self._sd_poll_timer.timeout.connect(self._poll_inline_playback)
        self._boot_pct: int = 0
        self._boot_phase_started_at: float = 0.0
        self._boot_stage_text: str = ""
        self._boot_progress_timer = QTimer(self)
        self._boot_progress_timer.setInterval(120)
        self._boot_progress_timer.timeout.connect(self._tick_boot_progress)

        if IS_WIN:
            # Integrated single-row dark titlebar (zero white Win10 bar, saves 32px height)
            self.setWindowFlags(
                Qt.WindowType.Window
                | Qt.WindowType.FramelessWindowHint
                | Qt.WindowType.WindowMinimizeButtonHint
                | Qt.WindowType.WindowMaximizeButtonHint
                | Qt.WindowType.WindowSystemMenuHint
            )

        win_ico = _build_app_window_icon()
        if not win_ico.isNull():
            self.setWindowIcon(win_ico)

        self.go2rtc = backend.Go2RTCManager()
        self.workers: List[WorkerThread] = []
        self.cameras: List[Dict[str, Any]] = []
        self.active_streams: List[str] = []
        self.tile_map: Dict[str, CameraTileWidget] = {}
        self._quality_gen: Dict[str, int] = {}
        self.maximized_stream: Optional[str] = None

        cfg = backend.load_config()
        ui_prefs = cfg.get("desktop_prefs", {})
        raw_theme = str(ui_prefs.get("theme", "dark") or "dark")
        self.theme: str = raw_theme if raw_theme in ("dark", "light") else "dark"
        global CURRENT_THEME
        CURRENT_THEME = self.theme
        self._themed_icons: List[tuple[QPushButton, str, int, str]] = []
        raw_layout = ui_prefs.get("layout", "grid-4")
        self.layout_mode: str = raw_layout if raw_layout in ("grid-4", "hero-lr", "hero-tb", "grid-1", "grid-9") else "grid-4"
        self.fit_mode: str = ui_prefs.get("fit_mode", "fill")
        if not ui_prefs.get("v3_hd_migrated"):
            # Migrate old v2 configs that had smart_quality=True (which forced sub-tiles to 640x360 SD)
            self.smart_quality = False
            ui_prefs["smart_quality"] = False
            ui_prefs["v3_hd_migrated"] = True
            cfg["desktop_prefs"] = ui_prefs
            backend.save_config(cfg)
        else:
            self.smart_quality = bool(ui_prefs.get("smart_quality", False))
        self.auto_play_on_start: bool = bool(ui_prefs.get("auto_play_on_start", False))
        self._play_all_requested = self.auto_play_on_start
        self.smooth_anim: bool = bool(ui_prefs.get("smooth_anim", True))
        self.sharp_scaling: bool = bool(ui_prefs.get("sharp_scaling", False))
        try:
            self.volume: int = max(0, min(100, int(ui_prefs.get("volume", 100))))
        except Exception:
            self.volume = 100
        self._vol_save_timer = QTimer(self)
        self._vol_save_timer.setSingleShot(True)
        self._vol_save_timer.setInterval(400)
        self._vol_save_timer.timeout.connect(self._save_prefs)
        self._last_interacted_sid: Optional[str] = None
        self._space_consumed: bool = False
        self._toast_timer = QTimer(self)
        self._toast_timer.setSingleShot(True)
        self._toast_timer.setInterval(2800)
        self._toast_timer.timeout.connect(self._hide_toast)
        self._stage_anim: Optional[QParallelAnimationGroup] = None
        self._empty_stage_box: Optional[QWidget] = None
        self._empty_title: Optional[QLabel] = None
        self._empty_pct_lbl: Optional[QLabel] = None
        self._empty_progress_bar: Optional[QProgressBar] = None
        self._empty_message: Optional[QLabel] = None
        self._empty_action: Optional[QPushButton] = None
        self._resize_cursor_active: bool = False
        self._drag_reorder_sid: Optional[str] = None
        self._drag_reorder_target: Optional[str] = None
        self._drag_reorder_origin: Optional[QPointF] = None
        self._drag_reorder_active: bool = False
        self._drag_cursor_set: bool = False
        self.immersive: bool = False
        self.playback_bar_visible: bool = bool(ui_prefs.get("playback_bar_visible", True))
        self._has_saved_accounts: bool = bool(cfg.get("accounts"))
        self._pre_immersive_playback_bar: bool = self.playback_bar_visible
        self.saved_streams: List[str] = list(ui_prefs.get("active_streams", []))
        self.region: str = cfg.get("region", "cn")

        self._build_ui()
        app_inst = QApplication.instance()
        if app_inst is not None:
            app_inst.setStyleSheet(build_app_qss(self.theme))
            app_inst.installEventFilter(self)
        self._start_engine()

    def _make_icon_btn(
        self,
        icon_name: str,
        tip: str,
        on_click: Callable[[], Any],
        icon_size: int = 15,
        color_key: str = "icon",
    ) -> QPushButton:
        b = QPushButton()
        b.setIcon(make_vec_icon(icon_name, tc(color_key), icon_size))
        b.setIconSize(QSize(icon_size, icon_size))
        b.setFixedSize(28, 26)
        b.setProperty("iconBtn", True)
        b.setFocusPolicy(Qt.FocusPolicy.NoFocus)
        b.setToolTip(tip)
        b.clicked.connect(lambda _=False, fn=on_click: fn())
        self._themed_icons.append((b, icon_name, icon_size, color_key))
        return b

    def _style_status_pill(self) -> None:
        self.status_bar_lbl.setStyleSheet(
            f"background:{tc('badge_bg')};color:{tc('badge_fg')};border:1px solid {tc('badge_border')};"
            "border-radius:10px;padding:2px 10px;font-size:10.5px;"
        )

    def _toggle_theme(self) -> None:
        self.apply_theme("light" if self.theme == "dark" else "dark")

    def _sync_theme_btn(self) -> None:
        if not hasattr(self, "theme_btn"):
            return
        is_dark = self.theme == "dark"
        self.theme_btn.setToolTip("切换为浅色皮肤" if is_dark else "切换为深色皮肤")
        self.theme_btn.update()

    def apply_theme(self, theme: str, save: bool = True, notify: bool = True) -> None:
        new_theme = "light" if theme == "light" else "dark"
        global CURRENT_THEME
        CURRENT_THEME = new_theme
        self.theme = new_theme

        app_inst = QApplication.instance()
        if app_inst is not None:
            app_inst.setStyleSheet(build_app_qss(new_theme))

        # Refresh all registered topbar & sidebar vector icons
        for btn, icon_name, icon_size, color_key in self._themed_icons:
            if hasattr(self, "theme_btn") and btn is self.theme_btn:
                continue
            else:
                btn.setIcon(make_vec_icon(icon_name, tc(color_key), icon_size))
        self._sync_theme_btn()

        self._brand_lbl.setStyleSheet(f"font-size:14.5px;font-weight:600;letter-spacing:-0.4px;color:{tc('ink')};background:transparent;")
        self.cam_count_lbl.setStyleSheet(f"color:{tc('ink3')};font-size:11px;font-weight:600;letter-spacing:0.2px;background:transparent;")
        self._foot_sep.setStyleSheet(f"background:{tc('line_soft')};")
        if hasattr(self, "_ver_foot_lbl"):
            self._ver_foot_lbl.setStyleSheet(f"color:{tc('ink3')};font-size:10px;font-family:{_MONO_FONT};background:transparent;")
        if self.boot_state == BootState.ENGINE_FAILED:
            self.engine_lbl.setStyleSheet(f"color:{tc('status_err')};font-size:11px;background:transparent;")
        elif self.boot_state in (BootState.RUNNING, BootState.FAST_BOOTING, BootState.SYNCING_CLOUD, BootState.NO_ACCOUNT):
            self.engine_lbl.setStyleSheet(f"color:{tc('status_ok')};font-size:10.5px;background:transparent;")
        else:
            self.engine_lbl.setStyleSheet(f"color:{tc('ink3')};font-size:10.5px;background:transparent;")
        self._style_status_pill()
        if IS_WIN and hasattr(self, "_win_sep2"):
            self._win_sep2.setStyleSheet(f"background:{tc('line')};margin:0 4px 0 6px;")
            self._win_min_btn.setIcon(make_vec_icon("win-min", tc("icon_muted"), 12))
            ico_max = "win-restore" if self.window_mode == WindowMode.MAXIMIZED else "win-max"
            self.win_max_btn.setIcon(make_vec_icon(ico_max, tc("icon_muted"), 11))
            self._win_close_btn.setIcon(make_vec_icon("win-close", tc("icon_muted"), 11))
            _apply_win_dark_titlebar(int(self.winId()))

        self.stage.refresh_theme()
        self.playback_drawer.refresh_theme()
        if hasattr(self, "ptz_overlay"):
            self.ptz_overlay.refresh_theme()
        self.sidebar.update()
        self.topbar.update()
        self.update()
        self._style_empty_progress()
        self._sync_all_playback_button()
        for tile in self.tile_map.values():
            tile.refresh_theme()
        self._render_camera_list()

        if self._empty_stage_box is not None:
            self._empty_stage_box.deleteLater()
            self._empty_stage_box = None
            self._empty_title = None
            self._empty_pct_lbl = None
            self._empty_progress_bar = None
            self._empty_message = None
            self._empty_action = None
            if not self.active_streams:
                self.render_stage(animate=False)

        if save:
            self._save_prefs()
        if notify:
            self.toast("已切换为浅色皮肤" if new_theme == "light" else "已切换为深色皮肤")

    def _build_ui(self) -> None:
        self._win_root = QWidget()
        self._win_root.setObjectName("winRoot")
        self._win_root.setProperty("framed", IS_WIN)
        self.setCentralWidget(self._win_root)
        main_row = QHBoxLayout(self._win_root)
        main_row.setContentsMargins(1 if IS_WIN else 0, 1 if IS_WIN else 0, 1 if IS_WIN else 0, 1 if IS_WIN else 0)
        main_row.setSpacing(0)

        # ================= Left Tactile Fluted Sidebar (228px) =================
        self.sidebar = _FlutedFrame(border_side="right")
        self.sidebar.setObjectName("sidebar")
        self.sidebar.setFixedWidth(228)
        sb = QVBoxLayout(self.sidebar)
        sb.setContentsMargins(12, 12, 12, 10)
        sb.setSpacing(10)

        # Clean CamDeck Brand Header (obsidian icon + crisp wordmark)
        brand_row = QHBoxLayout()
        brand_row.setSpacing(8)
        logo_lbl = QLabel()
        logo_lbl.setFixedSize(24, 24)
        ico_file = _resolve_brand_icon_path()
        if ico_file is not None and ico_file.exists():
            logo_lbl.setPixmap(_load_hidpi_pixmap(ico_file, 24, 24))
        logo_lbl.setStyleSheet("background:transparent;")
        brand_row.addWidget(logo_lbl)
        self._brand_lbl = QLabel("CamDeck")
        self._brand_lbl.setStyleSheet(f"font-size:14.5px;font-weight:600;letter-spacing:-0.4px;color:{tc('ink')};background:transparent;")
        brand_row.addWidget(self._brand_lbl)
        brand_row.addStretch()

        refresh_btn = self._make_icon_btn("refresh", "刷新设备列表", self.load_cameras, icon_size=14, color_key="icon_muted")
        brand_row.addWidget(refresh_btn)

        login_btn = self._make_icon_btn("user-plus", "添加 / 切换小米账号", self.open_login_dialog, icon_size=14, color_key="icon_muted")
        brand_row.addWidget(login_btn)
        sb.addLayout(brand_row)

        # Keep account/region combos internally for zero-regression sync; managed cleanly in Settings dialog
        self.account_combo = QComboBox(self)
        self.account_combo.setVisible(False)
        self.account_combo.currentIndexChanged.connect(self._on_account_changed)
        self.region_combo = QComboBox(self)
        self.region_combo.setVisible(False)
        for code, label in [("cn", "CN"), ("sg", "SG"), ("de", "DE"), ("us", "US"), ("i2", "IN"), ("ru", "RU")]:
            self.region_combo.addItem(label, code)
        idx = self.region_combo.findData(self.region)
        if idx >= 0:
            self.region_combo.setCurrentIndex(idx)
        self.region_combo.currentIndexChanged.connect(self._on_region_changed)

        # Camera list section header
        ch_row = QHBoxLayout()
        self.cam_count_lbl = QLabel("摄像机 · 0")
        self.cam_count_lbl.setStyleSheet(f"color:{tc('ink3')};font-size:11px;font-weight:600;letter-spacing:0.2px;background:transparent;")
        ch_row.addWidget(self.cam_count_lbl)
        ch_row.addStretch()
        sb.addLayout(ch_row)

        # Camera list
        self.cam_scroll = QScrollArea()
        self.cam_scroll.setWidgetResizable(True)
        self.cam_list_widget = QWidget()
        self.cam_list_widget.setObjectName("transparentHost")
        self.cam_list_widget.setStyleSheet("QWidget#transparentHost { background: transparent; }")
        self.cam_list_layout = QVBoxLayout(self.cam_list_widget)
        self.cam_list_layout.setContentsMargins(0, 0, 2, 0)
        self.cam_list_layout.setSpacing(6)
        self.cam_list_layout.addStretch()
        self.cam_scroll.setWidget(self.cam_list_widget)
        sb.addWidget(self.cam_scroll, stretch=1)

        # Clean Sidebar footer (engine status only — Settings lives in topbar)
        self._foot_sep = QFrame()
        self._foot_sep.setFixedHeight(1)
        self._foot_sep.setStyleSheet(f"background:{tc('line_soft')};")
        sb.addWidget(self._foot_sep)
        foot_row = QHBoxLayout()
        self.engine_lbl = QLabel("● 启动中...")
        self.engine_lbl.setStyleSheet(f"color:{tc('ink3')};font-size:10.5px;background:transparent;")
        foot_row.addWidget(self.engine_lbl)
        foot_row.addStretch()
        self._ver_foot_lbl = QLabel(f"v{DISPLAY_VERSION}")
        self._ver_foot_lbl.setToolTip(f"CamDeck v{DISPLAY_VERSION} ({_ARCH_LABEL})")
        self._ver_foot_lbl.setStyleSheet(f"color:{tc('ink3')};font-size:10px;font-family:{_MONO_FONT};background:transparent;")
        foot_row.addWidget(self._ver_foot_lbl)
        sb.addLayout(foot_row)

        main_row.addWidget(self.sidebar)
        self.sidebar.hide()

        # ================= Right Main Area =================
        right_col = QVBoxLayout()
        right_col.setContentsMargins(0, 0, 0, 0)
        right_col.setSpacing(0)

        # Spacious 40px Designeer Monochrome Topbar (integrated frameless titlebar on Windows)
        self.topbar = DragTopBar(self)
        self.topbar.setObjectName("topbar")
        self.topbar.setFixedHeight(40)
        tb = QHBoxLayout(self.topbar)
        tb.setContentsMargins(10, 0, 0 if IS_WIN else 10, 0)
        tb.setSpacing(4)

        toggle_sb_btn = self._make_icon_btn("sidebar", "侧栏 (S)", self._toggle_sidebar, icon_size=15)
        tb.addWidget(toggle_sb_btn)

        # Tactile Designeer recessed well + raised keycap segmented layout switcher
        seg_group = QFrame()
        seg_group.setObjectName("segGroup")
        seg_group.setFixedHeight(30)
        sg_lay = QHBoxLayout(seg_group)
        sg_lay.setContentsMargins(3, 2, 3, 2)
        sg_lay.setSpacing(2)

        self.layout_btns: Dict[str, QPushButton] = {}
        for mode, icon_name, tip in [
            ("grid-4", "grid4", "2×2 满屏"),
            ("hero-lr", "hero-lr", "3/4+1/4 左右"),
            ("hero-tb", "hero-tb", "3/4+1/4 上下"),
            ("grid-1", "grid1", "单屏"),
            ("grid-9", "grid9", "9 屏"),
        ]:
            b = self._make_icon_btn(icon_name, tip, lambda m=mode: self._set_layout(m), icon_size=15)
            b.setFixedSize(28, 24)
            self.layout_btns[mode] = b
            sg_lay.addWidget(b)
        tb.addSpacing(4)
        tb.addWidget(seg_group)

        tb.addStretch()

        # Quiet auto-hiding monochrome status pill centered in topbar (replaces permanent 22px bottom bar; Win32 HWND safe)
        self.status_bar_lbl = QLabel("")
        self.status_bar_lbl.setFixedHeight(22)
        self.status_bar_lbl.setMaximumWidth(420)
        self.status_bar_lbl.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self._style_status_pill()
        self.status_bar_lbl.setVisible(False)
        tb.addWidget(self.status_bar_lbl)

        tb.addStretch()

        self.play_all_btn = self._make_icon_btn("play", "播放全部", self._toggle_all_playback, icon_size=15)
        tb.addWidget(self.play_all_btn)

        self.playback_btn = self._make_icon_btn("history", "回看 (Ctrl+R)", self._toggle_playback_drawer, icon_size=15)
        tb.addWidget(self.playback_btn)

        snap_all_btn = self._make_icon_btn("camera", "截取全部画面", self._snap_all, icon_size=15)
        tb.addWidget(snap_all_btn)

        fs_btn = self._make_icon_btn("expand", "全屏 (F11)", self._toggle_fullscreen, icon_size=14)
        tb.addWidget(fs_btn)

        self.theme_btn = TactileThemeSwitch(self.topbar)
        self.theme_btn.setToolTip("切换为浅色皮肤" if self.theme == "dark" else "切换为深色皮肤")
        self.theme_btn.clicked.connect(self._toggle_theme)
        tb.addSpacing(2)
        tb.addWidget(self.theme_btn)
        tb.addSpacing(2)

        settings_btn = self._make_icon_btn("settings", "设置 (Ctrl+,)", self._open_settings_dialog, icon_size=14)
        tb.addWidget(settings_btn)

        if IS_WIN:
            self._win_sep2 = QFrame()
            self._win_sep2.setFixedSize(1, 14)
            self._win_sep2.setStyleSheet(f"background:{tc('line')};margin:0 4px 0 6px;")
            tb.addWidget(self._win_sep2)

            self._win_min_btn = QPushButton()
            self._win_min_btn.setIcon(make_vec_icon("win-min", tc("icon_muted"), 12))
            self._win_min_btn.setIconSize(QSize(12, 12))
            self._win_min_btn.setFixedSize(42, 40)
            self._win_min_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
            self._win_min_btn.setProperty("winBtn", True)
            self._win_min_btn.setToolTip("最小化")
            self._win_min_btn.clicked.connect(self.showMinimized)
            tb.addWidget(self._win_min_btn)

            self.win_max_btn = QPushButton()
            self.win_max_btn.setIcon(make_vec_icon("win-max", tc("icon_muted"), 11))
            self.win_max_btn.setIconSize(QSize(11, 11))
            self.win_max_btn.setFixedSize(42, 40)
            self.win_max_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
            self.win_max_btn.setProperty("winBtn", True)
            self.win_max_btn.setToolTip("最大化 / 还原")
            self.win_max_btn.clicked.connect(self._toggle_custom_maximize)
            tb.addWidget(self.win_max_btn)

            self._win_close_btn = QPushButton()
            self._win_close_btn.setIcon(make_vec_icon("win-close", tc("icon_muted"), 11))
            self._win_close_btn.setIconSize(QSize(11, 11))
            self._win_close_btn.setFixedSize(44, 40)
            self._win_close_btn.setFocusPolicy(Qt.FocusPolicy.NoFocus)
            self._win_close_btn.setProperty("winClose", True)
            self._win_close_btn.setToolTip("关闭")
            self._win_close_btn.clicked.connect(self.close)
            tb.addWidget(self._win_close_btn)

        right_col.addWidget(self.topbar)

        # Zero-reparent Animated Video Stage (tiles never recreate HWND or reconnect RTSP!)
        self.stage = AnimatedStageWidget(lambda: self.render_stage(animate=False), self)
        right_col.addWidget(self.stage, stretch=1)

        # Always-Ready Compact Bottom Playback Dock (hidden until an account/camera exists for a clean first-run welcome)
        self.playback_drawer = PlaybackDrawerWidget(self)
        _initial_pb_visible = self.playback_bar_visible and self._has_saved_accounts
        self.playback_drawer.setVisible(_initial_pb_visible)
        self.playback_drawer.play_requested.connect(self._play_review_clip)
        self.playback_drawer.cloud_refresh_requested.connect(self._load_cloud_events)
        self.playback_drawer.sd_refresh_requested.connect(self._load_sd_timeline)
        self.playback_drawer.sd_seek_requested.connect(self._seek_sd_inline)
        self.playback_drawer.sd_live_requested.connect(self._return_to_live)
        self.playback_drawer.sd_pause_toggled.connect(self._pause_sd_inline)
        self.playback_drawer.sd_mute_toggled.connect(self._mute_sd_inline)
        self.playback_drawer.sd_ptz_toggled.connect(self._toggle_ptz_overlay)
        self.playback_drawer.sd_cam_changed.connect(self._select_sd_camera)
        self.playback_drawer.status_hint.connect(self.toast)
        self.playback_drawer.close_requested.connect(self._toggle_playback_drawer)
        right_col.addWidget(self.playback_drawer)
        if _initial_pb_visible:
            self._sd_poll_timer.start()

        # Floating translucent PTZ joystick (Tool window so it floats cleanly above native Win32 video HWNDs)
        self.ptz_overlay = PtzFloatingOverlay(self)
        self.ptz_overlay.direction_changed.connect(self._send_ptz)
        self.ptz_overlay.closed.connect(lambda: self.playback_drawer._style_sd_ptz_btn(False))

        main_row.addLayout(right_col, stretch=1)

        # Shortcuts
        bind_shortcut(self, "S", self._toggle_sidebar)
        bind_shortcut(self, "H", self._toggle_immersive)
        bind_shortcut(self, "Ctrl+R", self._toggle_playback_drawer)
        bind_shortcut(self, "Ctrl+,", self._open_settings_dialog)
        bind_shortcut(self, "F11", self._toggle_fullscreen)
        bind_shortcut(self, "Escape", self._exit_modes)

        self._sync_topbar()
        self.render_stage(animate=False)

    def _open_settings_dialog(self) -> None:
        dlg = SettingsDialog(self)
        qt_exec(dlg)

    def showEvent(self, event: Any) -> None:
        super().showEvent(event)
        if IS_WIN and not self._dark_bar_applied:
            self._dark_bar_applied = True
            _apply_win_dark_titlebar(int(self.winId()))

    @property
    def _is_custom_maximized(self) -> bool:
        return self.window_mode == WindowMode.MAXIMIZED

    def _apply_window_chrome_for_mode(self) -> None:
        is_normal = self.window_mode == WindowMode.NORMAL
        if hasattr(self, "_win_root"):
            self._win_root.setProperty("framed", IS_WIN and is_normal)
            m = 1 if (IS_WIN and is_normal) else 0
            self._win_root.layout().setContentsMargins(m, m, m, m)
            self._win_root.style().unpolish(self._win_root)
            self._win_root.style().polish(self._win_root)
        if hasattr(self, "win_max_btn"):
            ico = "win-restore" if self.window_mode == WindowMode.MAXIMIZED else "win-max"
            self.win_max_btn.setIcon(make_vec_icon(ico, tc("icon_muted"), 11))

    def _set_window_mode(self, target: WindowMode) -> None:
        """Single authoritative WindowMode transition (NORMAL <-> MAXIMIZED <-> FULLSCREEN)."""
        if target == self.window_mode:
            self._apply_window_chrome_for_mode()
            return
        self._syncing_window_mode = True
        try:
            prev = self.window_mode
            if prev == WindowMode.NORMAL:
                self._normal_geo = self.geometry()
            if target == WindowMode.FULLSCREEN:
                self._pre_fullscreen_mode = prev if prev != WindowMode.FULLSCREEN else WindowMode.NORMAL
                self.window_mode = WindowMode.FULLSCREEN
                self.showFullScreen()
            elif target == WindowMode.MAXIMIZED:
                if prev == WindowMode.FULLSCREEN:
                    self.showNormal()
                self.window_mode = WindowMode.MAXIMIZED
                if IS_WIN:
                    scr = self.screen() or QApplication.primaryScreen()
                    if scr is not None:
                        self.setGeometry(scr.availableGeometry())
                else:
                    self.showMaximized()
            else:  # WindowMode.NORMAL
                if prev == WindowMode.FULLSCREEN or self.isFullScreen() or self.isMaximized():
                    self.showNormal()
                self.window_mode = WindowMode.NORMAL
                if IS_WIN and self._normal_geo is not None:
                    self.setGeometry(self._normal_geo)
            self._apply_window_chrome_for_mode()
        finally:
            self._syncing_window_mode = False

    def changeEvent(self, event: Any) -> None:
        super().changeEvent(event)
        if event.type() == QEventType.WindowStateChange:
            if self.isMinimized():
                self._close_ptz_overlay()
            elif hasattr(self, "ptz_overlay") and self.ptz_overlay.isVisible():
                QTimer.singleShot(0, self._reposition_ptz_overlay)
            if not self._syncing_window_mode:
                if self.isFullScreen():
                    self.window_mode = WindowMode.FULLSCREEN
                elif self.isMaximized():
                    self.window_mode = WindowMode.MAXIMIZED
                elif self.window_mode == WindowMode.FULLSCREEN:
                    self.window_mode = WindowMode.NORMAL
                self._apply_window_chrome_for_mode()

    def moveEvent(self, event: Any) -> None:
        super().moveEvent(event)
        if hasattr(self, "ptz_overlay") and self.ptz_overlay.isVisible():
            self._reposition_ptz_overlay()

    def resizeEvent(self, event: Any) -> None:
        super().resizeEvent(event)
        if hasattr(self, "ptz_overlay") and self.ptz_overlay.isVisible():
            self._reposition_ptz_overlay()

    def _toggle_custom_maximize(self) -> None:
        if self.window_mode == WindowMode.MAXIMIZED:
            self._set_window_mode(WindowMode.NORMAL)
        else:
            self._set_window_mode(WindowMode.MAXIMIZED)

    def _hit_edges(self, global_pos: Any) -> Any:
        margin = 6
        local = self.mapFromGlobal(global_pos)
        w, h = self.width(), self.height()
        edges: Any = None
        if local.x() <= margin:
            edges = Qt.Edge.LeftEdge
        elif local.x() >= w - margin:
            edges = Qt.Edge.RightEdge
        if local.y() <= margin:
            edges = Qt.Edge.TopEdge if edges is None else (edges | Qt.Edge.TopEdge)
        elif local.y() >= h - margin:
            edges = Qt.Edge.BottomEdge if edges is None else (edges | Qt.Edge.BottomEdge)
        return edges

    def _tile_at_global_pos(self, global_pt: Any) -> Optional[str]:
        for sid in self.active_streams:
            tile = self.tile_map.get(sid)
            if tile is not None and tile.isVisible() and tile.rect().contains(tile.mapFromGlobal(global_pt)):
                return sid
        return None

    def _set_tile_drag_prop(self, sid: Optional[str], prop: str, active: bool) -> None:
        if not sid:
            return
        tile = self.tile_map.get(sid)
        if tile is None or tile.state == TileState.DESTROYED:
            return
        if bool(tile.property(prop)) == bool(active):
            return
        tile.setProperty(prop, bool(active))
        tile.style().unpolish(tile)
        tile.style().polish(tile)

    def _cancel_drag_reorder(self) -> None:
        self._set_tile_drag_prop(self._drag_reorder_sid, "dragSource", False)
        self._set_tile_drag_prop(self._drag_reorder_target, "dragTarget", False)
        self._drag_reorder_sid = None
        self._drag_reorder_target = None
        self._drag_reorder_origin = None
        self._drag_reorder_active = False
        if self._drag_cursor_set:
            self._drag_cursor_set = False
            try:
                QApplication.restoreOverrideCursor()
            except Exception:
                pass

    def _swap_stream_positions(self, sid_a: str, sid_b: str) -> bool:
        if sid_a == sid_b or sid_a not in self.active_streams or sid_b not in self.active_streams:
            return False
        idx_a = self.active_streams.index(sid_a)
        idx_b = self.active_streams.index(sid_b)
        self.active_streams[idx_a], self.active_streams[idx_b] = (
            self.active_streams[idx_b],
            self.active_streams[idx_a],
        )
        self._save_prefs()
        self.render_stage(animate=True, raise_sid=sid_a)
        self._render_camera_list()
        tile_a = self.tile_map.get(sid_a)
        if tile_a is not None:
            tile_a.flash_focus()
        if self.smart_quality and (idx_a == 0 or idx_b == 0):
            self._apply_smart_quality_to_active()
        cam_a = next((c for c in self.cameras if c["stream_id"] == sid_a), None)
        cam_b = next((c for c in self.cameras if c["stream_id"] == sid_b), None)
        name_a = cam_a["name"] if cam_a else sid_a
        name_b = cam_b["name"] if cam_b else sid_b
        if idx_b == 0:
            self.toast(f"已将「{name_a}」拖到主屏")
        elif idx_a == 0:
            self.toast(f"已将「{name_b}」切到主屏")
        else:
            self.toast(f"已调换「{name_a}」与「{name_b}」的位置")
        return True

    def _is_text_input_focused(self, obj: Any) -> bool:
        if QApplication.activePopupWidget() is not None:
            return True
        if QApplication.activeModalWidget() is not None:
            return True
        for w in (obj, QApplication.focusWidget()):
            if isinstance(w, (QLineEdit, QTextEdit, QPlainTextEdit, QAbstractSpinBox, QComboBox)):
                return True
        return False

    def _resolve_keyboard_target_tile(self) -> Optional[CameraTileWidget]:
        # 1. Maximized single tile
        if self.maximized_stream:
            t = self.tile_map.get(self.maximized_stream)
            if t is not None and t.isVisible():
                return t
        # 2. Active SD inline playback drawer
        if self.playback_drawer.isVisible() and self.playback_drawer.source == "sd":
            sd_sid = self.playback_drawer.current_sid()
            t = self.tile_map.get(sd_sid)
            if t is not None and t.isVisible() and t._sd_playback_mode:
                return t
        visible_tiles: List[CameraTileWidget] = [
            t for sid in self.active_streams
            if (t := self.tile_map.get(sid)) is not None and t.isVisible()
        ]
        if not visible_tiles:
            return None
        # 3. Tile currently under mouse cursor (when pointer is inside window)
        try:
            gpos = QCursor.pos()
            if self.rect().contains(self.mapFromGlobal(gpos)):
                hover_sid = self._tile_at_global_pos(gpos)
                if hover_sid and (t := self.tile_map.get(hover_sid)) is not None and t.isVisible():
                    return t
        except Exception:
            pass
        # 4. Sole visible tile (1-grid)
        if len(visible_tiles) == 1:
            return visible_tiles[0]
        # 5. Last clicked tile
        if self._last_interacted_sid:
            t = self.tile_map.get(self._last_interacted_sid)
            if t is not None and t.isVisible():
                return t
        # 6. Sole actively playing tile, else primary first tile
        playing_tiles = [t for t in visible_tiles if not t.is_paused()]
        if len(playing_tiles) == 1:
            return playing_tiles[0]
        return visible_tiles[0]

    def _handle_space_toggle(self) -> bool:
        tile = self._resolve_keyboard_target_tile()
        if tile is None:
            return False
        was_sd = bool(tile._sd_playback_mode and not tile.is_paused())
        was_mpv_paused = bool(tile._mpv_paused)
        was_standby = tile.is_paused()
        tile.toggle_stream_pause()
        cname = str(tile.cam.get("name") or tile.stream_id)
        if was_sd:
            self.toast(f"{'继续回看' if was_mpv_paused else '已暂停回看'} · {cname}")
        elif was_standby:
            self.toast(f"开始播放 · {cname}")
        else:
            self.toast(f"已待机 · {cname}")
        return True

    def _handle_volume_step(self, delta: int) -> bool:
        tile = self._resolve_keyboard_target_tile()
        if tile is None:
            return False
        vol = tile.adjust_volume(delta)
        cname = str(tile.cam.get("name") or tile.stream_id)
        self.toast(f"已静音 · {cname}" if tile.muted else f"音量 {vol}% · {cname}")
        return True

    def _handle_mute_toggle(self) -> bool:
        tile = self._resolve_keyboard_target_tile()
        if tile is None:
            return False
        tile.toggle_mute()
        cname = str(tile.cam.get("name") or tile.stream_id)
        self.toast(f"已静音 · {cname}" if tile.muted else f"音量 {tile.volume}% · {cname}")
        return True

    def _on_tile_volume_changed(self, _sid: str, vol: int) -> None:
        if vol > 0:
            self.volume = max(0, min(100, int(vol)))
            self._vol_save_timer.start()

    def eventFilter(self, obj: Any, event: Any) -> bool:
        et = event.type()
        if et == QEventType.WindowDeactivate and self._drag_reorder_sid is not None:
            self._cancel_drag_reorder()
            return super().eventFilter(obj, event)
        if et == QEventType.KeyPress and isinstance(obj, QWidget) and obj.window() is self:
            key = event.key()
            mods = event.modifiers()
            if mods == Qt.KeyboardModifier.NoModifier and not self._is_text_input_focused(obj):
                if key == Qt.Key.Key_Space:
                    if event.isAutoRepeat():
                        event.accept()
                        return True
                    if self._handle_space_toggle():
                        self._space_consumed = True
                        event.accept()
                        return True
                elif key == Qt.Key.Key_M and not event.isAutoRepeat():
                    if self._handle_mute_toggle():
                        event.accept()
                        return True
                elif key == Qt.Key.Key_Up:
                    if self._handle_volume_step(5):
                        event.accept()
                        return True
                elif key == Qt.Key.Key_Down:
                    if self._handle_volume_step(-5):
                        event.accept()
                        return True
                elif key in (Qt.Key.Key_Left, Qt.Key.Key_Right):
                    if self.playback_drawer.isVisible() and self.playback_drawer.source == "sd":
                        step = -5 if key == Qt.Key.Key_Left else 5
                        target = self.playback_drawer.step_sd_seconds(step)
                        if target is not None:
                            self.toast(f"回看定位 · {time.strftime('%H:%M:%S', time.localtime(target))}")
                            event.accept()
                            return True
            elif mods == Qt.KeyboardModifier.ShiftModifier and not self._is_text_input_focused(obj):
                if key in (Qt.Key.Key_Left, Qt.Key.Key_Right) and self.playback_drawer.isVisible() and self.playback_drawer.source == "sd":
                    step = -30 if key == Qt.Key.Key_Left else 30
                    target = self.playback_drawer.step_sd_seconds(step)
                    if target is not None:
                        self.toast(f"回看定位 · {time.strftime('%H:%M:%S', time.localtime(target))}")
                        event.accept()
                        return True
        elif et == QEventType.KeyRelease and self._space_consumed and event.key() == Qt.Key.Key_Space:
            self._space_consumed = False
            event.accept()
            return True
        if et == QEventType.MouseButtonPress and isinstance(obj, QWidget) and obj.window() is self:
            try:
                hit_sid = self._tile_at_global_pos(event_global_pos(event).toPoint())
                if hit_sid:
                    self._last_interacted_sid = hit_sid
                    if self.playback_drawer.isVisible() and self.playback_drawer.source == "sd" and hit_sid != self.playback_drawer.current_sid():
                        self._sync_playback_bar_focus(hit_sid, fetch_if_missing=True)
            except Exception:
                pass
        # Global Ctrl + Mouse Wheel zoom: works over any visible camera tile regardless of focus
        if et == QEventType.Wheel and _is_zoom_modifier(event.modifiers()):
            if isinstance(obj, QWidget) and obj.window() is self:
                gp = event_global_pos(event)
                gpi = gp.toPoint()
                for tile in self.tile_map.values():
                    if tile.isVisible() and tile.rect().contains(tile.mapFromGlobal(gpi)):
                        delta = event.angleDelta().y() or event.angleDelta().x()
                        tile.adjust_zoom(int(delta), anchor_global=gp)
                        event.accept()
                        return True
        # Global Ctrl + Left Drag tile reorder (works on live, paused, or zoomed tiles without accidental click swaps)
        if et == QEventType.MouseButtonPress and event.button() == Qt.MouseButton.LeftButton and _is_zoom_modifier(event.modifiers()):
            if isinstance(obj, QWidget) and obj.window() is self and not self.maximized_stream:
                if not isinstance(obj, QPushButton) or bool(getattr(obj, "_allow_drag_reorder", False)):
                    gpi = event_global_pos(event).toPoint()
                    src_sid = self._tile_at_global_pos(gpi)
                    visible_count = sum(1 for s in self.active_streams if (t := self.tile_map.get(s)) is not None and t.isVisible())
                    if src_sid is not None and visible_count >= 2:
                        self._drag_reorder_sid = src_sid
                        self._drag_reorder_target = None
                        self._drag_reorder_origin = event_global_pos(event)
                        self._drag_reorder_active = False
                        event.accept()
                        return True
        elif et == QEventType.MouseMove and self._drag_reorder_sid is not None:
            if not (event.buttons() & Qt.MouseButton.LeftButton):
                self._cancel_drag_reorder()
            else:
                gp = event_global_pos(event)
                if not self._drag_reorder_active and self._drag_reorder_origin is not None:
                    dx = gp.x() - self._drag_reorder_origin.x()
                    dy = gp.y() - self._drag_reorder_origin.y()
                    if dx * dx + dy * dy >= 36.0:
                        self._drag_reorder_active = True
                        self._set_tile_drag_prop(self._drag_reorder_sid, "dragSource", True)
                        if not self._drag_cursor_set:
                            QApplication.setOverrideCursor(Qt.CursorShape.ClosedHandCursor)
                            self._drag_cursor_set = True
                        cam = next((c for c in self.cameras if c["stream_id"] == self._drag_reorder_sid), None)
                        cname = cam["name"] if cam else self._drag_reorder_sid
                        self.toast(f"拖动「{cname}」到目标画面松开即可换位")
                if self._drag_reorder_active:
                    hit_sid = self._tile_at_global_pos(gp.toPoint())
                    new_target = hit_sid if (hit_sid and hit_sid != self._drag_reorder_sid) else None
                    if new_target != self._drag_reorder_target:
                        self._set_tile_drag_prop(self._drag_reorder_target, "dragTarget", False)
                        self._drag_reorder_target = new_target
                        self._set_tile_drag_prop(self._drag_reorder_target, "dragTarget", True)
                event.accept()
                return True
        elif et == QEventType.MouseButtonRelease and event.button() == Qt.MouseButton.LeftButton and self._drag_reorder_sid is not None:
            src_sid = self._drag_reorder_sid
            was_active = self._drag_reorder_active
            target_sid = self._tile_at_global_pos(event_global_pos(event).toPoint()) if was_active else None
            self._cancel_drag_reorder()
            if was_active and target_sid and target_sid != src_sid:
                self._swap_stream_positions(src_sid, target_sid)
            event.accept()
            return True
        if IS_WIN and not self._is_custom_maximized and not self.isFullScreen():
            if et == QEventType.MouseButtonPress and event.button() == Qt.MouseButton.LeftButton:
                if isinstance(obj, QWidget) and obj.window() is self:
                    gp = event_global_pos(event).toPoint()
                    edges = self._hit_edges(gp)
                    if edges:
                        wh = self.windowHandle()
                        if wh is not None:
                            wh.startSystemResize(edges)
                            return True
            elif et == QEventType.MouseMove and not (event.buttons() & Qt.MouseButton.LeftButton):
                if isinstance(obj, QWidget) and obj.window() is self:
                    gp = event_global_pos(event).toPoint()
                    edges = self._hit_edges(gp)
                    if edges in (Qt.Edge.LeftEdge | Qt.Edge.TopEdge, Qt.Edge.RightEdge | Qt.Edge.BottomEdge):
                        self.setCursor(Qt.CursorShape.SizeFDiagCursor)
                        self._resize_cursor_active = True
                    elif edges in (Qt.Edge.RightEdge | Qt.Edge.TopEdge, Qt.Edge.LeftEdge | Qt.Edge.BottomEdge):
                        self.setCursor(Qt.CursorShape.SizeBDiagCursor)
                        self._resize_cursor_active = True
                    elif edges in (Qt.Edge.LeftEdge, Qt.Edge.RightEdge):
                        self.setCursor(Qt.CursorShape.SizeHorCursor)
                        self._resize_cursor_active = True
                    elif edges in (Qt.Edge.TopEdge, Qt.Edge.BottomEdge):
                        self.setCursor(Qt.CursorShape.SizeVerCursor)
                        self._resize_cursor_active = True
                    elif self._resize_cursor_active:
                        self.unsetCursor()
                        self._resize_cursor_active = False
        return super().eventFilter(obj, event)

    def toast(self, msg: str) -> None:
        text = str(msg or "").strip()
        self.status_bar_lbl.setText(text)
        if text:
            self.status_bar_lbl.setVisible(True)
            self._toast_timer.start()
        else:
            self._toast_timer.stop()
            self.status_bar_lbl.setVisible(False)

    def _hide_toast(self) -> None:
        self.status_bar_lbl.setVisible(False)

    def _run_bg(self, fn: Callable[[], Any], on_ok: Callable[[Any], None], on_err: Callable[[str], None]) -> None:
        w = WorkerThread(fn, self)
        self.workers.append(w)
        w.finished_ok.connect(lambda result: on_ok(result) if not self._closing else None)
        w.failed.connect(lambda error: on_err(error) if not self._closing else None)

        def _cleanup(worker: WorkerThread = w) -> None:
            if worker in self.workers:
                self.workers.remove(worker)
            try:
                worker.deleteLater()
            except RuntimeError:
                pass

        w.finished.connect(_cleanup)
        w.start()

    def _save_prefs(self) -> None:
        self.saved_streams = list(self.active_streams)
        cfg = backend.load_config()
        cfg["region"] = self.region
        cfg["desktop_prefs"] = {
            "theme": self.theme,
            "layout": self.layout_mode,
            "fit_mode": self.fit_mode,
            "smart_quality": self.smart_quality,
            "auto_play_on_start": self.auto_play_on_start,
            "smooth_anim": self.smooth_anim,
            "sharp_scaling": self.sharp_scaling,
            "volume": self.volume,
            "playback_bar_visible": self.playback_bar_visible,
            "v3_hd_migrated": True,
            "active_streams": list(self.active_streams),
        }
        backend.save_config(cfg)

    def _sync_all_playback_button(self) -> None:
        playing = any(not t.is_paused() for t in self.tile_map.values())
        self.play_all_btn.setIcon(make_vec_icon("pause" if playing else "play", tc("icon"), 15))
        self.play_all_btn.setToolTip("全部待机" if playing else "播放全部")
        self.play_all_btn.setEnabled(bool(self.tile_map))

    def _sync_topbar(self) -> None:
        self._sync_all_playback_button()
        for mode, btn in self.layout_btns.items():
            btn.setProperty("active", mode == self.layout_mode)
            btn.style().unpolish(btn)
            btn.style().polish(btn)

        self.playback_btn.setProperty("active", self.playback_drawer.isVisible())
        self.playback_btn.style().unpolish(self.playback_btn)
        self.playback_btn.style().polish(self.playback_btn)

    def _toggle_playback_drawer(self) -> None:
        show = not self.playback_drawer.isVisible()
        self.playback_bar_visible = show
        self.playback_drawer.setVisible(show)
        if show:
            self._ensure_playback_bar_ready(force_refresh=True)
        else:
            self._sd_poll_timer.stop()
            for sid, tile in list(self.tile_map.items()):
                if not tile.is_paused() and (
                    tile._sd_playback_mode
                    or sid in self._sd_control_busy
                    or sid in self._sd_control_pending
                    or bool(self._sd_direct_sources.get(sid))
                ):
                    self._return_to_live(sid)
        self._save_prefs()
        self._sync_topbar()

    def _preferred_playback_sid(self) -> str:
        valid_ids = {str(c.get("stream_id") or "") for c in self.cameras}
        for cand in (
            self.maximized_stream,
            self._last_interacted_sid,
            self.active_streams[0] if self.active_streams else None,
            self.cameras[0].get("stream_id") if self.cameras else None,
        ):
            if cand and cand in valid_ids:
                return str(cand)
        return ""

    def _sync_playback_bar_focus(self, sid: str, *, fetch_if_missing: bool = True) -> None:
        if not sid or not any(c.get("stream_id") == sid for c in self.cameras):
            return
        self.playback_drawer.set_cameras(self.cameras)
        self.playback_drawer.select_camera(sid, switch_to_sd=False)
        self._sync_inline_controls(sid)
        if hasattr(self, "ptz_overlay") and self.ptz_overlay.isVisible() and self.ptz_overlay.stream_id != sid:
            cam = next((c for c in self.cameras if c.get("stream_id") == sid), None)
            self.ptz_overlay.set_target(sid, str((cam or {}).get("name") or sid))
            self._reposition_ptz_overlay()
        if self.playback_drawer.source == "sd":
            cached = self._sd_timeline_cache.get(sid)
            if cached is not None:
                self.playback_drawer.set_sd_timeline(cached)
            elif fetch_if_missing and self.playback_drawer.isVisible():
                self.playback_drawer.set_sd_loading()
                self._load_sd_timeline(sid)

    def _ensure_playback_bar_ready(self, *, force_refresh: bool = False) -> None:
        if not self.cameras:
            return
        self.playback_drawer.set_cameras(self.cameras)
        if not self.playback_bar_visible or self.immersive:
            return
        if not self.playback_drawer.isVisible():
            self.playback_drawer.setVisible(True)
        target_sid = self.playback_drawer.current_sid()
        if not target_sid or not any(c.get("stream_id") == target_sid for c in self.cameras):
            target_sid = self._preferred_playback_sid()
        if target_sid:
            self.playback_drawer.select_camera(target_sid, switch_to_sd=False)
            self._sync_inline_controls(target_sid)
            if self.playback_drawer.source == "sd":
                cached = self._sd_timeline_cache.get(target_sid)
                if cached is not None and not force_refresh:
                    self.playback_drawer.set_sd_timeline(cached)
                else:
                    self.playback_drawer.refresh_current()
            elif force_refresh:
                self.playback_drawer.refresh_current()
        if not self._sd_poll_timer.isActive():
            self._sd_poll_timer.start()
        self._sync_topbar()

    def _load_sd_timeline(self, sid: str) -> None:
        cam = next((c for c in self.cameras if c["stream_id"] == sid), None)
        if not cam or not cam.get("base_url"):
            self.playback_drawer.set_sd_timeline(None, err_msg="未找到该设备的局域网地址")
            return
        base_url = str(cam["base_url"])
        self._sd_req_gen += 1
        req_gen = self._sd_req_gen

        def _job() -> Dict[str, Any]:
            qs = urllib.parse.urlencode({"src": base_url})
            # Keep client timeout strictly above Go's 20s CS2 RDT read deadline so slow SD indices
            # are not aborted prematurely by the UI layer.
            code, body, _ = self.go2rtc.api_request(f"/api/xiaomi/timeline?{qs}", timeout=24.0)
            if code != 200:
                msg = body.decode("utf-8", errors="replace").strip()
                raise RuntimeError(msg or f"HTTP {code}")
            return json.loads(body.decode("utf-8"))

        def _on_ok(data: Dict[str, Any]) -> None:
            if self._closing or req_gen != self._sd_req_gen:
                return
            self._sd_timeline_cache[sid] = data
            if self.playback_drawer.current_sid() != sid or self.playback_drawer.source != "sd":
                return
            self.playback_drawer.set_sd_timeline(data)

        def _on_err(e: str) -> None:
            if self._closing or req_gen != self._sd_req_gen or self.playback_drawer.current_sid() != sid or self.playback_drawer.source != "sd":
                return
            self.playback_drawer.set_sd_timeline(None, err_msg=e)
            self.toast(f"SD 卡时间轴读取失败：{e}")

        self._run_bg(_job, _on_ok, _on_err)

    def _open_sd_playback(self, sid: str, target_ts: int = 0) -> None:
        if not any(c["stream_id"] == sid for c in self.cameras):
            return
        self.playback_bar_visible = True
        self._select_sd_camera(sid)
        self.playback_drawer.set_cameras(self.cameras)
        self.playback_drawer.select_camera(sid)
        self.playback_drawer.show()
        self._sync_inline_controls(sid)
        cached = self._sd_timeline_cache.get(sid)
        if cached:
            self.playback_drawer.set_sd_timeline(cached)
        else:
            self.playback_drawer.refresh_current()
        self._sd_poll_timer.start()
        self._sync_topbar()
        if target_ts > 0:
            self._seek_sd_inline(sid, target_ts, 1)

    def _select_sd_camera(self, sid: str) -> None:
        # Ensure the selected camera is visible on stage without scrambling primary layout or waking paused feeds.
        if sid not in self.active_streams:
            if self.layout_mode == "grid-1" and self.active_streams:
                self._remove_stream(self.active_streams[0])
            self._add_stream(sid)
        elif self.layout_mode == "grid-1" and self.active_streams and self.active_streams[0] != sid:
            self._promote_primary(sid)
        elif self.maximized_stream and self.maximized_stream != sid:
            self.maximized_stream = sid
            self.render_stage(animate=True, raise_sid=sid)
        else:
            tile = self.tile_map.get(sid)
            if tile is not None:
                tile.flash_focus()
        self._sync_inline_controls(sid)

    def _sync_inline_controls(self, sid: str) -> None:
        if self.playback_drawer.current_sid() != sid:
            return
        tile = self.tile_map.get(sid)
        is_pb = bool(tile and tile._sd_playback_mode)
        in_flight = sid in self._sd_control_busy or sid in self._sd_control_pending
        cur_ts = self._sd_positions.get(sid, 0)
        if in_flight and not is_pb and self.playback_drawer._sd_current_ts > 1_000_000_000:
            is_pb = True
            cur_ts = self.playback_drawer._sd_current_ts
        self.playback_drawer.set_sd_state(
            is_pb,
            cur_ts,
            speed=None if in_flight else (tile._sd_speed if (tile and is_pb) else None),
            paused=not tile or tile.is_paused() or tile._mpv_paused,
            muted=tile.muted if tile else True,
        )

    def _on_tile_playback_changed(self, sid: str) -> None:
        tile = self.tile_map.get(sid)
        if tile and tile.is_paused():
            self._sd_control_gen[sid] = self._sd_control_gen.get(sid, 0) + 1
            self._sd_control_pending.pop(sid, None)
            self._sd_positions.pop(sid, None)
            source = self._sd_direct_sources.pop(sid, "")
            if source:
                self._discard_sd_source(source)
        self._sync_all_playback_button()
        self._sync_inline_controls(sid)

    def _toggle_all_playback(self) -> None:
        playing = any(not t.is_paused() for t in self.tile_map.values())
        self._play_all_requested = not playing
        tiles = list(self.tile_map.values())
        if playing:
            for tile in tiles:
                tile.pause_stream()
        else:
            cold_idx = 0
            stagger = IS_WIN and sum(1 for t in tiles if t.player is None) > 1
            for tile in tiles:
                if stagger and tile.player is None and cold_idx > 0:
                    delay_ms = cold_idx * 45
                    QTimer.singleShot(
                        delay_ms,
                        lambda t=tile: t.play_stream()
                        if (not self._closing and self._play_all_requested and t.is_paused())
                        else None,
                    )
                    cold_idx += 1
                else:
                    if tile.player is None:
                        cold_idx += 1
                    tile.play_stream()
        self._sync_all_playback_button()
        self.toast("全部画面已待机" if playing else "正在播放全部画面")

    def _seek_sd_inline(self, sid: str, ts: int, speed: int = 1) -> None:
        if ts <= 0:
            return
        self._queue_sd_control(sid, "seek", ts, speed)

    def _return_to_live(self, sid: str) -> None:
        self._queue_sd_control(sid, "live", 0, 1)

    def _queue_sd_control(self, sid: str, action: str, ts: int, speed: int) -> None:
        if self._closing:
            return
        cam = next((c for c in self.cameras if c["stream_id"] == sid), None)
        if not cam or not cam.get("did"):
            self.toast("未找到该摄像机的回看连接信息")
            return
        if sid not in self.tile_map:
            self._add_stream(sid)
        tile = self.tile_map[sid]
        if tile.recording:
            self.toast("请先停止该画面的录像，再切换回看或实时")
            self._sync_inline_controls(sid)
            return
        valid_speed = speed if speed in PLAYBACK_SPEEDS else 1
        if action == "seek":
            tile._sd_speed = valid_speed
        gen = self._sd_control_gen.get(sid, 0) + 1
        self._sd_control_gen[sid] = gen
        # One worker per camera; intermediate clicks collapse to the latest target.
        self._sd_control_pending[sid] = (gen, action, ts, valid_speed)
        if self._use_direct_sd and action == "seek":
            tile.prepare_sd_source()
        else:
            tile.play_stream()
        tile.set_mpv_paused(False)
        self._drain_sd_control(sid)

    def _discard_sd_source(self, name: str) -> None:
        if not name or self._closing:
            return
        def _delete() -> None:
            qs = urllib.parse.urlencode({"src": name})
            self.go2rtc.api_request(f"/api/streams?{qs}", method="DELETE", timeout=2.0)
        self._run_bg(_delete, lambda _result: None, lambda _error: None)

    def _drain_sd_control(self, sid: str) -> None:
        if self._closing or sid in self._sd_control_busy:
            return
        request = self._sd_control_pending.pop(sid, None)
        tile = self.tile_map.get(sid)
        if request is None or tile is None or tile.is_paused():
            return
        gen, action, ts, speed = request
        did = str(tile.cam["did"])
        channel = str(tile.cam.get("channel") or "")
        base_url = str(tile.cam.get("base_url") or "")
        direct_seek = self._use_direct_sd and action == "seek"
        direct_live = action == "live" and bool(self._sd_direct_sources.get(sid))
        self._sd_control_busy.add(sid)
        self.toast("正在跳转回看…" if action == "seek" else "正在切回实时…")

        def _pb_qs(**extra: Any) -> str:
            params: Dict[str, Any] = {"did": did}
            if channel:
                params["channel"] = channel
            params.update(extra)
            return urllib.parse.urlencode(params)

        def _job() -> Optional[Dict[str, Any]]:
            if direct_seek:
                # Release any previous direct SD source first and wait for the camera CS2 session to close
                # so switching speeds (1x -> 4x -> 16x) never collides with the old playback slot.
                prev_src = self._sd_direct_sources.get(sid, "")
                if prev_src:
                    try:
                        del_qs = urllib.parse.urlencode({"src": prev_src})
                        self.go2rtc.api_request(f"/api/streams?{del_qs}", method="DELETE", timeout=2.0)
                    except Exception:
                        pass
                wait_deadline = time.monotonic() + 1.4
                min_wait_until = time.monotonic() + 0.18
                while not self._closing and self._sd_control_gen.get(sid) == gen:
                    try:
                        p_qs = _pb_qs()
                        p_code, p_body, _ = self.go2rtc.api_request(f"/api/xiaomi/playback?{p_qs}", timeout=1.0)
                        p_info = json.loads(p_body.decode("utf-8")) if p_code == 200 else {}
                        if not p_info.get("active") and time.monotonic() >= min_wait_until:
                            break
                    except Exception:
                        if time.monotonic() >= min_wait_until:
                            break
                    if time.monotonic() >= wait_deadline:
                        break
                    threading.Event().wait(0.06)
                with self._stream_reg_lock:
                    if self._closing or self._sd_control_gen.get(sid) != gen:
                        return None
                    source = urllib.parse.urlparse(base_url)
                    if not source.hostname:
                        raise RuntimeError("该摄像机没有可用的回看地址，请重新加载设备")
                    params = urllib.parse.parse_qs(source.query, keep_blank_values=True)
                    params["playback"] = [str(ts)]
                    params["speed"] = [str(speed)]
                    params.pop("endtime", None)
                    playback_source = source._replace(query=urllib.parse.urlencode(params, doseq=True)).geturl()
                    name = f"sd_{sid}_{gen}"
                    qs = urllib.parse.urlencode({"name": name, "src": playback_source})
                    # PATCH is transient; do not persist a historical source into go2rtc.yaml.
                    code, _, _ = self.go2rtc.api_request(f"/api/streams?{qs}", method="PATCH", timeout=5.0)
                    if not 200 <= code < 300:
                        raise RuntimeError(f"打开回看失败 (HTTP {code})")
                    return {"ok": True, "direct_source": name, "file_start": ts, "offset": 0}
            if direct_live:
                return {"ok": True, "reconnect_live": True, "direct_live": True}
            deadline = time.monotonic() + 12.0
            while not self._closing and self._sd_control_gen.get(sid) == gen:
                # Coordinate producer replacement (quality/boot) with playback commands.
                with self._stream_reg_lock:
                    if self._closing or self._sd_control_gen.get(sid) != gen:
                        return None
                    qs = _pb_qs()
                    code, body, _ = self.go2rtc.api_request(f"/api/xiaomi/playback?{qs}", timeout=2.0)
                    if code == 404:
                        raise RuntimeError("当前版本不支持回看，请先更新")
                    pos = json.loads(body.decode("utf-8")) if code == 200 else {}
                    if pos.get("active"):
                        qs = _pb_qs(action=action, ts=ts, speed=speed)
                        code, body, _ = self.go2rtc.api_request(
                            f"/api/xiaomi/playback?{qs}", method="POST", timeout=8.0,
                        )
                        if code != 200:
                            raise RuntimeError(body.decode("utf-8", errors="replace").strip() or f"HTTP {code}")
                        result = json.loads(body.decode("utf-8"))
                        if not result.get("ok"):
                            raise RuntimeError("摄像机未接受回看请求")
                        if action == "live":
                            # Some firmware acknowledges live mode but sends no new video.
                            # Confirm a keyframe, then reopen only the RTSP consumer if needed.
                            confirm_until = time.monotonic() + 0.8
                            while time.monotonic() < confirm_until:
                                if self._closing or self._sd_control_gen.get(sid) != gen:
                                    return None
                                try:
                                    pos_qs = _pb_qs()
                                    pos_code, pos_body, _ = self.go2rtc.api_request(
                                        f"/api/xiaomi/playback?{pos_qs}", timeout=1.0,
                                    )
                                    confirmed = json.loads(pos_body.decode("utf-8")) if pos_code == 200 else {}
                                    if confirmed.get("active") and not confirmed.get("is_playback") and confirmed.get("seeking") is False:
                                        return result
                                except Exception:
                                    break
                                threading.Event().wait(0.08)
                            result["reconnect_live"] = True
                        return result
                if time.monotonic() >= deadline:
                    raise RuntimeError("摄像机连接尚未就绪，请稍后重试")
                threading.Event().wait(0.15)
            return None

        def _finish(data: Optional[Dict[str, Any]], error: str = "") -> None:
            self._sd_control_busy.discard(sid)
            current = self.tile_map.get(sid)
            if not self._closing and current is tile and self._sd_control_gen.get(sid) == gen:
                if error:
                    if direct_seek:
                        tile.pause_stream()
                    self.toast(f"回看切换失败：{error}")
                elif data:
                    actual_ts = int(data.get("file_start", ts)) + int(data.get("offset", 0)) if action == "seek" else 0
                    self._sd_positions[sid] = actual_ts
                    previous_source = self._sd_direct_sources.get(sid, "")
                    if data.get("direct_source"):
                        name = str(data["direct_source"])
                        self._sd_direct_sources[sid] = name
                        tile.load_sd_source(f"rtsp://127.0.0.1:{backend.GO2RTC_RTSP_PORT}/{name}", speed)
                        self.toast(f"正在加载回看 ({speed}×)…" if speed > 1 else "正在加载回看…")
                        if previous_source and previous_source != name:
                            self._discard_sd_source(previous_source)
                    else:
                        tile.set_sd_playback_badge(action == "seek", speed)
                        tile._last_progress_at = time.time()
                        if data.get("direct_live"):
                            tile._playback_url = None
                            self._sd_direct_sources.pop(sid, None)
                        if data.get("reconnect_live"):
                            tile.restart_live_playback()
                            self.toast("正在切回实时…")
                        else:
                            if action == "seek":
                                self.toast(f"已切换到回看 ({speed}×)" if speed > 1 else "已切换到回看")
                            else:
                                # Restore standard live-stream demux/decode options when returning in-place (macOS)
                                if tile.player is not None:
                                    tile.player.set_property("demuxer-lavf-analyzeduration", "0.15")
                                    tile.player.set_property("demuxer-lavf-probesize", "65536")
                                    tile.player.set_property("vd-lavc-threads", "2")
                                self.toast("已返回实时画面")
                        if data.get("direct_live") and previous_source:
                            self._discard_sd_source(previous_source)
                self._sync_inline_controls(sid)
            elif data and data.get("direct_source"):
                self._discard_sd_source(str(data["direct_source"]))
            self._drain_sd_control(sid)

        self._run_bg(_job, _finish, lambda error: _finish(None, error))

    def _pause_sd_inline(self, sid: str, paused: bool) -> None:
        tile = self.tile_map.get(sid)
        if not tile:
            self._add_stream(sid)
            tile = self.tile_map.get(sid)
        if not tile:
            return
        if tile._sd_playback_mode:
            if not paused and self._sd_positions.get(sid):
                # The camera continues sending during local pause; resume at the frozen pointer.
                self._seek_sd_inline(sid, self._sd_positions[sid], tile._sd_speed)
            else:
                tile.set_mpv_paused(paused)
        elif paused:
            tile.pause_stream()
        else:
            tile.play_stream()
        self._sync_inline_controls(sid)

    def _mute_sd_inline(self, sid: str) -> None:
        tile = self.tile_map.get(sid)
        if tile:
            tile.toggle_mute()
            self._sync_inline_controls(sid)

    def _poll_inline_playback(self) -> None:
        if self._closing or self._sd_poll_busy or not self.playback_drawer.isVisible() or self.playback_drawer.source != "sd":
            return
        sid = self.playback_drawer.current_sid()
        tile = self.tile_map.get(sid)
        if not tile or sid in self._sd_control_busy:
            return
        in_sd = bool(
            tile._sd_playback_mode
            or sid in self._sd_control_pending
            or bool(self._sd_direct_sources.get(sid))
        )
        if not in_sd:
            # Keep the live-edge playhead gently current with zero network traffic.
            if not self.playback_drawer.sd_timeline._scrubbing_playhead and not self.playback_drawer._sd_is_playback:
                self.playback_drawer.sd_timeline.set_playhead(time.time(), is_live=True, auto_follow=False)
            return
        if tile.state != TileState.PLAYING or tile._mpv_paused:
            return
        did = str(tile.cam.get("did", ""))
        channel = str(tile.cam.get("channel") or "")
        if not did:
            return
        gen = self._sd_control_gen.get(sid, 0)
        self._sd_poll_busy = True

        def _job() -> Dict[str, Any]:
            params: Dict[str, Any] = {"did": did}
            if channel:
                params["channel"] = channel
            qs = urllib.parse.urlencode(params)
            code, body, _ = self.go2rtc.api_request(f"/api/xiaomi/playback?{qs}", timeout=1.5)
            return json.loads(body.decode("utf-8")) if code == 200 else {}

        def _done(pos: Dict[str, Any]) -> None:
            self._sd_poll_busy = False
            if self._closing or self.tile_map.get(sid) is not tile or self._sd_control_gen.get(sid, 0) != gen:
                return
            if tile.is_paused() or tile._mpv_paused or sid in self._sd_control_busy:
                return
            if pos.get("active"):
                is_playback = bool(pos.get("is_playback"))
                tile.set_sd_playback_badge(is_playback, int(pos.get("speed") or 1))
                ts = int(pos.get("ts") or 0)
                if is_playback and ts > 1_000_000_000:
                    self._sd_positions[sid] = ts
                elif not is_playback:
                    self._sd_positions.pop(sid, None)
                self._sync_inline_controls(sid)

        self._run_bg(_job, _done, lambda _error: _done({}))

    def _load_cloud_events(self, sid: str) -> None:
        cam = next((c for c in self.cameras if c["stream_id"] == sid), None)
        if not cam or not cam.get("did"):
            self.playback_drawer.set_cloud_clips([])
            return
        did, model, cname = str(cam["did"]), str(cam.get("model", "")), str(cam.get("name", sid))
        region = self.region
        hours = self.playback_drawer.selected_hours()
        uid = str(self.account_combo.currentData() or "")
        self._cloud_req_gen += 1
        req_gen = self._cloud_req_gen
        self.playback_drawer.count_lbl.setText("加载中...")

        def _job() -> List[Dict[str, Any]]:
            cli = backend.get_micloud_client(uid)
            if not cli:
                raise RuntimeError("请先用米家扫码登录获取云端权限")
            raw = cli.get_cloud_events(region, did, model, hours=hours, limit=50)
            out: List[Dict[str, Any]] = []
            for ev in raw:
                out.append({
                    "id": f"cloud_{ev['fileId']}",
                    "file_id": ev["fileId"],
                    "did": did,
                    "model": model,
                    "is_alarm": bool(ev.get("isAlarm", True)),
                    "name": f"{cname} · {ev.get('eventType', '动态事件')}",
                    "ts": float(ev.get("createTimeMs", 0)) / 1000.0,
                    "duration": int(ev.get("durationSec", 0)),
                    "is_cloud": True,
                })
            return out

        def _on_ok(clips: List[Dict[str, Any]]) -> None:
            if req_gen != self._cloud_req_gen:
                return
            self.playback_drawer.set_cloud_clips(clips)

        def _on_err(e: str) -> None:
            if req_gen != self._cloud_req_gen:
                return
            self.playback_drawer.set_cloud_clips([])
            self.toast(f"云端事件加载失败: {e}")

        self._run_bg(_job, _on_ok, _on_err)

    def _play_review_clip(self, clip: Dict[str, Any]) -> None:
        if self._opening_clip:
            return
        if not clip.get("is_cloud"):
            path = clip.get("path", "")
            if path and Path(path).exists():
                self._opening_clip = True
                dlg = PlaybackDialog(clip.get("name", "回看"), path, self, volume=self.volume)
                try:
                    qt_exec(dlg)
                finally:
                    dlg._cleanup()
                    dlg.deleteLater()
                    self._opening_clip = False
            return
        self._opening_clip = True
        region = self.region
        did, model, fid = clip.get("did", ""), clip.get("model", ""), clip.get("file_id", "")
        is_alarm = bool(clip.get("is_alarm", True))
        uid = str(self.account_combo.currentData() or "")
        self.toast("正在加载云端录像…")

        def _job() -> CloudHLSProxy:
            cli = backend.get_micloud_client(uid)
            if not cli:
                raise RuntimeError("请先用米家扫码登录")
            m3u8 = cli.get_cloud_m3u8(region, did, model, fid, is_alarm=is_alarm)
            if "#EXTM3U" not in m3u8:
                raise RuntimeError("云端片段暂不可用（需开通小米云存储或片段已过期）")
            return CloudHLSProxy(m3u8)

        def _open(proxy: CloudHLSProxy) -> None:
            dlg: Optional[PlaybackDialog] = None
            try:
                self.toast(f"正在播放：{clip.get('name', '云端回看')}")
                dlg = PlaybackDialog(clip.get("name", "云端回看"), proxy.url, self, hls_proxy=proxy, volume=self.volume)
                qt_exec(dlg)
            finally:
                if dlg is not None:
                    dlg._cleanup()
                    dlg.deleteLater()
                proxy.stop()
                self._opening_clip = False

        def _err(e: str) -> None:
            self._opening_clip = False
            self.toast(f"云端回看加载失败：{e}")

        self._run_bg(_job, _open, _err)

    def _cycle_fit_mode(self) -> None:
        order = ["fill", "fit", "stretch"]
        self.fit_mode = order[(order.index(self.fit_mode) + 1) % len(order)] if self.fit_mode in order else "fill"
        self._sync_topbar()
        self._save_prefs()
        for tile in self.tile_map.values():
            tile.set_fit_mode(self.fit_mode)
        desc = {
            "fill": "画面模式：铺满",
            "fit": "画面模式：完整 16:9",
            "stretch": "画面模式：拉伸",
        }[self.fit_mode]
        self.toast(desc)

    def _toggle_immersive(self) -> None:
        self.immersive = not self.immersive
        if self.immersive:
            self._pre_immersive_playback_bar = self.playback_drawer.isVisible()
            self._close_ptz_overlay()
            self.sidebar.setVisible(False)
            self.playback_drawer.setVisible(False)
        else:
            if self._pre_immersive_playback_bar and self.playback_bar_visible:
                self.playback_drawer.setVisible(True)
        for tile in self.tile_map.values():
            tile.set_immersive(self.immersive)
        self._sync_topbar()
        if not self.immersive:
            self.toast("已退出沉浸模式")

    def _style_empty_progress(self) -> None:
        if (
            self._empty_stage_box is None
            or self._empty_pct_lbl is None
            or self._empty_progress_bar is None
        ):
            return
        is_dark = self.theme == "dark"
        track = "#2a2c34" if is_dark else "#e2e2de"
        chunk = tc("accent")
        self._empty_pct_lbl.setStyleSheet(
            f"color:{tc('ink')};font-size:20px;font-weight:700;background:transparent;"
            f"font-family:{_MONO_FONT};"
        )
        self._empty_progress_bar.setStyleSheet(
            f"QProgressBar{{background:{track};border:none;border-radius:2px;}}"
            f"QProgressBar::chunk{{background:{chunk};border-radius:2px;}}"
        )

    def _begin_boot_phase(self, state: BootState, min_pct: int, stage_text: str, *, reset: bool = False) -> None:
        self.boot_state = state
        self._boot_phase_started_at = time.time()
        self._boot_stage_text = stage_text
        self._boot_pct = min_pct if reset else max(self._boot_pct, min_pct)
        if not self._boot_progress_timer.isActive():
            self._boot_progress_timer.start()
        self._apply_boot_progress_ui()

    def _stop_boot_progress(self, final_state: BootState) -> None:
        self.boot_state = final_state
        self._boot_progress_timer.stop()
        if final_state == BootState.RUNNING:
            self._boot_pct = 100
        self._apply_boot_progress_ui()

    def _tick_boot_progress(self) -> None:
        if self._closing:
            self._boot_progress_timer.stop()
            return
        elapsed = max(0.0, time.time() - (self._boot_phase_started_at or time.time()))
        if self.boot_state == BootState.STARTING_ENGINE:
            target = int(12 + 30 * (1.0 - math.exp(-elapsed / 1.4)))
            pct = min(42, max(self._boot_pct, target))
            stage = "正在启动…"
        elif self.boot_state == BootState.FAST_BOOTING:
            target = int(52 + 40 * (1.0 - math.exp(-elapsed / 0.9)))
            pct = min(92, max(self._boot_pct, target))
            stage = "正在加载摄像机…"
        elif self.boot_state == BootState.SYNCING_CLOUD:
            target = int(46 + 46 * (1.0 - math.exp(-elapsed / 1.8)))
            pct = min(92, max(self._boot_pct, target))
            stage = "正在加载摄像机…"
        else:
            self._boot_progress_timer.stop()
            return
        self._boot_pct = pct
        self._boot_stage_text = stage
        self._apply_boot_progress_ui()

    def _apply_boot_progress_ui(self) -> None:
        loading = self.boot_state in (BootState.STARTING_ENGINE, BootState.FAST_BOOTING, BootState.SYNCING_CLOUD)
        if loading and not self.active_streams:
            self.cam_count_lbl.setText(f"加载中 {self._boot_pct}%")
        if (
            self._empty_stage_box is not None
            and self._empty_pct_lbl is not None
            and self._empty_progress_bar is not None
            and self._empty_message is not None
            and self._empty_action is not None
            and not self.active_streams
        ):
            self._empty_pct_lbl.setVisible(loading)
            self._empty_progress_bar.setVisible(loading)
            if loading:
                self._empty_pct_lbl.setText(f"{self._boot_pct}%")
                self._empty_progress_bar.setValue(self._boot_pct)
                self._empty_message.setText(self._boot_stage_text or "正在加载摄像机…")
                self._empty_action.setText(f"正在加载 {self._boot_pct}%")
                self._empty_action.setEnabled(False)

    def _on_tile_loading_progress(self, _sid: str, _pct: int) -> None:
        if self._closing:
            return
        active_tiles = [t for t in self.tile_map.values() if t.state not in (TileState.PAUSED, TileState.DESTROYED)]
        if not active_tiles:
            return
        loading_tiles = [
            t for t in active_tiles
            if t.state in (TileState.CREATED, TileState.WAITING_HWND, TileState.CONNECTING, TileState.WAITING_FRAME)
        ]
        if loading_tiles:
            if len(active_tiles) == 1:
                t0 = loading_tiles[0]
                cname = t0.cam.get("name", t0.stream_id)
                self.toast(f"正在加载「{cname}」… {t0._loading_pct}%")
            else:
                ready_n = sum(1 for t in active_tiles if t.state == TileState.PLAYING)
                avg_pct = sum(100 if t.state == TileState.PLAYING else t._loading_pct for t in active_tiles) // len(active_tiles)
                self.toast(f"正在加载摄像机 ({ready_n}/{len(active_tiles)} · {avg_pct}%)")
        elif all(t.state == TileState.PLAYING for t in active_tiles):
            if len(active_tiles) == 1:
                cname = active_tiles[0].cam.get("name", active_tiles[0].stream_id)
                self.toast(f"「{cname}」已就绪")
            else:
                self.toast(f"已就绪（{len(active_tiles)} 路）")

    def _start_engine(self) -> None:
        self._begin_boot_phase(BootState.STARTING_ENGINE, 12, "正在启动…", reset=True)
        self.render_stage(animate=False)
        # Pre-map libmpv DLL/dylib in background while go2rtc starts so first Play has zero DLL stall
        threading.Thread(target=preload_libmpv, args=(backend.BIN_DIR,), daemon=True).start()

        def _job() -> List[str]:
            self.go2rtc.start()
            cfg = backend.sync_yaml_tokens_to_config()
            code, body, _ = self.go2rtc.api_request("/api/xiaomi")
            go_uids: List[str] = []
            if code == 200:
                try:
                    go_uids = [str(x) for x in json.loads(body.decode("utf-8"))]
                except Exception:
                    pass
            return sorted(set(go_uids) | set(cfg.get("accounts", {}).keys()))

        def _ok(uids: List[str]) -> None:
            self.engine_lbl.setText("● 服务正常")
            self.engine_lbl.setStyleSheet(f"color:{tc('status_ok')};font-size:10.5px;background:transparent;")
            self._populate_accounts(uids)
            if uids:
                # Strict sequential state transition: FAST_BOOTING -> SYNCING_CLOUD (eliminates concurrent double-PUT race!)
                if not self._boot_from_cached_cameras(on_complete=lambda: self.load_cameras(silent=True)):
                    self.load_cameras(silent=False)
            else:
                self._stop_boot_progress(BootState.NO_ACCOUNT)
                self.playback_drawer.setVisible(False)
                self._sd_poll_timer.stop()
                self._sync_topbar()
                self.render_stage(animate=False)
                self.toast("请点击登录按钮或在设置中登录小米账号")

        def _err(err: str) -> None:
            self._stop_boot_progress(BootState.ENGINE_FAILED)
            self.engine_lbl.setText("● 服务异常")
            self.engine_lbl.setStyleSheet(f"color:{tc('status_err')};font-size:11px;background:transparent;")
            self.render_stage(animate=False)
            QMessageBox.critical(self, "启动失败", f"后台服务启动失败：\n{err}")

        self._run_bg(_job, _ok, _err)

    def _populate_accounts(self, uids: List[str], select_uid: str = "") -> None:
        prev = select_uid or self.account_combo.currentData() or ""
        self.account_combo.blockSignals(True)
        self.account_combo.clear()
        if not uids:
            self.account_combo.addItem("未登录账号", "")
        else:
            for u in uids:
                self.account_combo.addItem(f"UID: {u}", u)
            idx = self.account_combo.findData(prev)
            if idx >= 0:
                self.account_combo.setCurrentIndex(idx)
        self.account_combo.blockSignals(False)

    def _on_account_changed(self) -> None:
        if self.account_combo.currentData():
            self.load_cameras()

    def _on_region_changed(self) -> None:
        self.region = str(self.region_combo.currentData() or "cn")
        self._save_prefs()
        if self.account_combo.currentData():
            self.load_cameras()

    def open_login_dialog(self) -> None:
        dlg = LoginDialog(self.go2rtc, self.region, self)
        dlg.logged_in.connect(self._after_login)
        qt_exec(dlg)

    def _after_login(self, uid: str) -> None:
        cfg = backend.sync_yaml_tokens_to_config()
        uids = sorted(cfg.get("accounts", {}).keys())
        if uid and uid not in uids:
            uids.append(uid)
        self._populate_accounts(uids, select_uid=uid)
        self.toast(f"账号 {uid} 登录成功，正在加载摄像机…")
        self.load_cameras()

    def _sync_go2rtc_streams(
        self,
        cams: List[Dict[str, Any]],
        initial: List[str],
        smart_q: bool,
        is_hero: bool,
        skip_sids: Optional[set[str]] = None,
        preserve_subtypes: Optional[Dict[str, str]] = None,
    ) -> None:
        """Serialized go2rtc stream sync: skip if exact URL already active, otherwise DELETE+PUT
        so stale SD/subtype=2 producers NEVER linger across hot-restarts or race with quality switches."""
        import concurrent.futures

        skip = skip_sids or set()
        kept_subtypes = preserve_subtypes or {}
        with self._stream_reg_lock:
            existing: Dict[str, List[str]] = {}
            try:
                code, body, _ = self.go2rtc.api_request("/api/streams", timeout=3)
                if code == 200:
                    parsed = json.loads(body.decode("utf-8"))
                    if isinstance(parsed, dict):
                        for k, v in parsed.items():
                            prods = v.get("producers") or [] if isinstance(v, dict) else []
                            existing[k] = [str(p.get("url", "")) for p in prods if isinstance(p, dict)]
            except Exception:
                pass

            def _reg_one(c: Dict[str, Any]) -> None:
                sid = c["stream_id"]
                if sid in skip:
                    return
                if sid in kept_subtypes and kept_subtypes[sid] in ("hd", "sd", "auto"):
                    sub = kept_subtypes[sid]
                else:
                    sub = "hd"
                    if smart_q and sid in initial:
                        pos = initial.index(sid)
                        if is_hero and pos > 0:
                            sub = "sd"
                        elif not is_hero and len(initial) >= 4 and pos > 0:
                            sub = "sd"
                c["subtype"] = sub
                u = urllib.parse.urlparse(c.get("base_url", ""))
                q = urllib.parse.parse_qs(u.query, keep_blank_values=True)
                q["subtype"] = ["4" if sub == "hd" else sub]
                q.pop("audio", None)
                ac_hint = str(c.get("acodec") or "").strip()
                if ac_hint:
                    q["acodec"] = [ac_hint]
                reg_url = urllib.parse.urlunparse((u.scheme, u.netloc, u.path, u.params, urllib.parse.urlencode(q, doseq=True), u.fragment))

                cur_urls = existing.get(sid)
                if cur_urls == [reg_url]:
                    return
                if sid in existing:
                    del_qs = urllib.parse.urlencode({"src": sid})
                    self.go2rtc.api_request(f"/api/streams?{del_qs}", method="DELETE", timeout=3)
                patch_qs = urllib.parse.urlencode({"name": sid, "src": reg_url})
                p_code, p_body, _ = self.go2rtc.api_request(f"/api/streams?{patch_qs}", method="PATCH", timeout=5)
                if not (200 <= p_code < 300):
                    print(
                        f"[go2rtc] PATCH stream {sid} failed: HTTP {p_code} {p_body.decode('utf-8', errors='replace')[:160]}",
                        file=sys.stderr,
                    )

            with concurrent.futures.ThreadPoolExecutor(max_workers=6) as ex:
                list(ex.map(_reg_one, cams))

    def _boot_from_cached_cameras(self, on_complete: Optional[Callable[[], None]] = None) -> bool:
        """Immediately display & start playing cached cameras on boot without waiting for cloud RTT."""
        cfg = backend.load_config()
        raw_cached = cfg.get("cached_cameras") or []
        if not isinstance(raw_cached, list) or not raw_cached:
            return False
        cam_meta = cfg.get("camera_meta") if isinstance(cfg.get("camera_meta"), dict) else {}
        cached = backend.expand_dual_lens_cameras(raw_cached, cam_meta)
        self._begin_boot_phase(BootState.FAST_BOOTING, 52, "正在加载摄像机…")
        self.cameras = cached
        initial = self._initial_camera_streams(cached)
        is_hero = self.layout_mode in ("hero-lr", "hero-tb")

        def _fast_reg() -> None:
            self._sync_go2rtc_streams(cached, initial, self.smart_quality, is_hero)

        def _after_reg(_: Any) -> None:
            if not self.active_streams and initial:
                for sid in initial:
                    self._add_stream(sid, render=False)
                self.render_stage()
            self._render_camera_list()
            self._ensure_playback_bar_ready()
            self._stop_boot_progress(BootState.RUNNING)
            if on_complete is not None:
                on_complete()

        def _on_err(_e: str) -> None:
            if on_complete is not None:
                on_complete()

        self._render_camera_list()
        self._run_bg(_fast_reg, _after_reg, _on_err)
        return True

    def load_cameras(self, silent: bool = False) -> None:
        uid = str(self.account_combo.currentData() or "")
        region = str(self.region_combo.currentData() or "cn")
        if not uid:
            self._stop_boot_progress(BootState.NO_ACCOUNT)
            self.cameras = []
            self.playback_drawer.setVisible(False)
            self._sd_poll_timer.stop()
            self._sync_topbar()
            self._render_camera_list()
            return
        self._begin_boot_phase(
            BootState.SYNCING_CLOUD,
            46 if not self.active_streams else 80,
            "正在加载摄像机…",
            reset=not bool(self._boot_pct),
        )

        if not silent:
            self.cam_count_lbl.setText(f"加载中 {self._boot_pct}%")
            self.toast(f"正在加载摄像机… {self._boot_pct}%")
        saved_streams = list(self.active_streams) if self.active_streams else list(self.saved_streams)
        existing_subtypes = {
            str(c["stream_id"]): str(c.get("subtype") or "")
            for c in self.cameras
            if c.get("stream_id") and c.get("subtype")
        }
        smart_q = self.smart_quality
        layout_m = self.layout_mode
        sd_active_sids = {
            sid for sid, tile in self.tile_map.items()
            if tile._sd_playback_mode or sid in self._sd_control_busy or sid in self._sd_control_pending
        }

        def _job() -> List[Dict[str, Any]]:
            import concurrent.futures
            cfg = backend.sync_yaml_tokens_to_config()
            cfg["region"] = region

            # Fetch go2rtc /api/xiaomi and MiCloud get_devices IN PARALLEL (cuts cloud RTT in half!)
            def _fetch_go2rtc() -> List[Dict[str, Any]]:
                qs = urllib.parse.urlencode({"id": uid, "region": region})
                code, body, _ = self.go2rtc.api_request(f"/api/xiaomi?{qs}", timeout=18)
                if code == 200:
                    try:
                        return json.loads(body.decode("utf-8")).get("sources") or []
                    except Exception:
                        pass
                return []

            def _fetch_micloud() -> Dict[str, Dict[str, Any]]:
                res: Dict[str, Dict[str, Any]] = {}
                client = backend.get_micloud_client(uid)
                if client:
                    try:
                        for dev in client.get_devices(region):
                            did = str(dev.get("did", ""))
                            if did:
                                res[did] = dev
                    except Exception:
                        pass
                return res

            with concurrent.futures.ThreadPoolExecutor(max_workers=2) as ex:
                f_go = ex.submit(_fetch_go2rtc)
                f_mc = ex.submit(_fetch_micloud)
                sources = f_go.result()
                cloud_by_did = f_mc.result()

            cams: List[Dict[str, Any]] = []
            seen = set()
            cam_meta = cfg.get("camera_meta") if isinstance(cfg.get("camera_meta"), dict) else {}

            for idx, src in enumerate(sources):
                url = src.get("url", "")
                name = src.get("name") or f"Camera {idx + 1}"
                u_parsed = urllib.parse.urlparse(url)
                u_qs = urllib.parse.parse_qs(u_parsed.query)
                did = (u_qs.get("did") or [""])[0]
                model = (u_qs.get("model") or [""])[0]
                local_ip = u_parsed.hostname or ""
                if did:
                    seen.add(did)
                cdev = cloud_by_did.get(did, {})
                profile = backend.DEVICE_PROFILES.get(model, {})
                stream_id = f"cam_{did}" if did else f"cam_{idx + 1}"
                ac_saved = str((cam_meta.get(did) or {}).get("acodec") or "") if did else ""
                cam_entry: Dict[str, Any] = {
                    "stream_id": stream_id,
                    "name": cdev.get("name") or name,
                    "did": did,
                    "model": model or cdev.get("model", ""),
                    "local_ip": local_ip or cdev.get("localip", ""),
                    "online": cdev.get("isOnline", True),
                    "base_url": url,
                    "subtype": "hd",
                    "ptz": bool(profile.get("ptz_direction", 1)),
                    "rtsp_url": f"rtsp://127.0.0.1:{backend.GO2RTC_RTSP_PORT}/{stream_id}",
                }
                if ac_saved:
                    cam_entry["acodec"] = ac_saved
                cams.append(cam_entry)

            for did, cdev in cloud_by_did.items():
                if did in seen:
                    continue
                model = str(cdev.get("model", ""))
                if not any(k in model.lower() for k in ("camera", "ipc", "cateye")):
                    continue
                local_ip = cdev.get("localip", "")
                url = f"xiaomi://{uid}:{region}@{local_ip}?did={did}&model={model}"
                stream_id = f"cam_{did}"
                profile = backend.DEVICE_PROFILES.get(model, {})
                ac_saved = str((cam_meta.get(did) or {}).get("acodec") or "") if did else ""
                cam_entry2: Dict[str, Any] = {
                    "stream_id": stream_id,
                    "name": cdev.get("name") or model,
                    "did": did,
                    "model": model,
                    "local_ip": local_ip,
                    "online": cdev.get("isOnline", False),
                    "base_url": url,
                    "subtype": "hd",
                    "ptz": bool(profile.get("ptz_direction", 1)),
                    "rtsp_url": f"rtsp://127.0.0.1:{backend.GO2RTC_RTSP_PORT}/{stream_id}",
                }
                if ac_saved:
                    cam_entry2["acodec"] = ac_saved
                cams.append(cam_entry2)

            cams = backend.expand_dual_lens_cameras(cams, cam_meta)

            # Pre-assign smart quality (Main HD / Sub SD) BEFORE registering streams!
            initial = self._initial_camera_streams(cams, saved_streams)
            is_hero = layout_m in ("hero-lr", "hero-tb")

            # Save fresh camera list to cache for instant next startup
            cfg["cached_cameras"] = cams
            backend.save_config(cfg)

            # Always run incremental go2rtc sync so newly bound cameras and DHCP IP changes take effect
            # immediately (unchanged URLs are skipped cleanly without interrupting active streams,
            # while current active ordering and manual HD/SD selections are preserved).
            self._sync_go2rtc_streams(
                cams,
                initial,
                smart_q,
                is_hero,
                skip_sids=sd_active_sids,
                preserve_subtypes=existing_subtypes,
            )

            return cams

        def _ok(cams: List[Dict[str, Any]]) -> None:
            self._stop_boot_progress(BootState.RUNNING)
            if not cams and self.cameras:
                return
            self.cameras = cams
            cam_by_sid = {c["stream_id"]: c for c in cams if c.get("stream_id")}
            for sid, tile in list(self.tile_map.items()):
                fresh = cam_by_sid.get(sid)
                if fresh is not None:
                    tile.update_camera_meta(fresh)
            if not silent:
                self.toast(f"已加载 {len(cams)} 路画面")
            if not self.active_streams and cams:
                initial = self._initial_camera_streams(cams)
                for sid in initial:
                    self._add_stream(sid, render=False)
                self.render_stage()
            self._render_camera_list()
            self._ensure_playback_bar_ready()

        def _err(err: str) -> None:
            self._stop_boot_progress(BootState.RUNNING if self.cameras else BootState.IDLE)
            if not self.cameras:
                self.cam_count_lbl.setText("摄像机 · 0")
            self.toast(f"加载摄像机失败: {err}")

        self._run_bg(_job, _ok, _err)

    def _render_camera_list(self) -> None:
        self.cam_count_lbl.setText(f"摄像机 · {len(self.cameras)}")
        self.playback_drawer.set_cameras(self.cameras)
        if not self.active_streams:
            self.render_stage(animate=False)
        while self.cam_list_layout.count() > 1:
            item = self.cam_list_layout.takeAt(0)
            w = item.widget()
            if w:
                w.hide()
                w.setParent(None)
                w.deleteLater()

        if not self.cameras:
            empty = QLabel("未发现摄像机\n点击上方「+ 登录」扫码")
            empty.setAlignment(Qt.AlignmentFlag.AlignCenter)
            empty.setStyleSheet(f"color:{tc('ink3')};padding:24px 8px;background:transparent;")
            self.cam_list_layout.insertWidget(0, empty)
            return

        for cam in self.cameras:
            sid = cam["stream_id"]
            is_doorbell = _is_doorbell_camera(cam)
            playing = (not is_doorbell) and (sid in self.active_streams)
            is_primary = playing and self.active_streams[0] == sid

            card = QFrame()
            card.setObjectName("camCard")
            card.setProperty("playing", playing)
            card.setProperty("primaryCard", is_primary)
            card.setCursor(Qt.CursorShape.PointingHandCursor)
            card.setToolTip("点击查看门铃录制的事件视频" if is_doorbell else "左键加入/定位画面 · 右键设为主屏或移出")
            card.mousePressEvent = lambda ev, s=sid: self._on_cam_card_click(ev, s)

            cl = QVBoxLayout(card)
            cl.setContentsMargins(11, 9, 10, 9)
            cl.setSpacing(4)

            top = QHBoxLayout()
            name_lbl = QLabel(cam.get("name", sid))
            name_lbl.setStyleSheet(f"font-weight:600;font-size:12px;color:{tc('ink') if (playing or is_doorbell) else tc('ink2')};background:transparent;")
            top.addWidget(name_lbl, stretch=1)
            dot = QLabel("●")
            dot_col = "#f59e0b" if is_doorbell else (tc('online_dot') if cam.get('online', True) else tc('offline_dot'))
            dot.setStyleSheet(f"color:{dot_col};font-size:8.5px;background:transparent;")
            top.addWidget(dot)
            cl.addLayout(top)

            meta = QHBoxLayout()
            meta.setSpacing(6)
            if is_doorbell:
                b = QLabel("门铃录像")
                b.setStyleSheet(
                    "background:rgba(245,158,11,0.16);color:#f59e0b;border:1px solid rgba(245,158,11,0.40);"
                    "border-radius:4px;padding:0px 5px;font-size:8.5px;font-weight:700;"
                )
                meta.addWidget(b)
            elif is_primary:
                b = QLabel("主屏")
                b.setStyleSheet(
                    f"background:{tc('badge_bg')};color:{tc('badge_fg')};border:1px solid {tc('badge_border')};"
                    "border-radius:4px;padding:0px 5px;font-size:8.5px;font-weight:700;"
                )
                meta.addWidget(b)
            elif playing:
                b = QLabel("监控中")
                b.setStyleSheet(
                    f"background:{tc('live_badge_bg')};color:{tc('live_badge_fg')};border:1px solid {tc('live_badge_border')};"
                    "border-radius:4px;padding:0px 5px;font-size:8.5px;font-weight:600;"
                )
                meta.addWidget(b)
            lens_role = str(cam.get("lens_role") or "")
            if lens_role in ("ptz", "fixed"):
                lb = QLabel("云台" if lens_role == "ptz" else "固定")
                lb.setStyleSheet(
                    f"background:{tc('live_badge_bg')};color:{tc('live_badge_fg')};border:1px solid {tc('live_badge_border')};"
                    "border-radius:4px;padding:0px 5px;font-size:8.5px;font-weight:600;"
                )
                meta.addWidget(lb)
            m_lbl = QLabel(cam.get("model", "camera").split(".")[-1])
            m_lbl.setStyleSheet(f"color:{tc('ink3')};font-size:10px;font-family:{_MONO_FONT};background:transparent;")
            meta.addWidget(m_lbl)
            meta.addStretch()
            cl.addLayout(meta)

            self.cam_list_layout.insertWidget(self.cam_list_layout.count() - 1, card)

    def _add_stream(self, sid: str, render: bool = True) -> None:
        if sid in self.active_streams:
            return
        cam = next((c for c in self.cameras if c["stream_id"] == sid), None)
        if not cam:
            return
        self.active_streams.append(sid)
        if sid not in self.tile_map:
            tile = CameraTileWidget(
                cam,
                fit_mode=self.fit_mode,
                immersive=self.immersive,
                start_paused=not self._play_all_requested,
                volume=self.volume,
                sharp_scaling=self.sharp_scaling,
                parent=self.stage,
            )
            tile.promote_requested.connect(self._promote_primary)
            tile.playback_state_changed.connect(self._on_tile_playback_changed)
            tile.sd_pause_requested.connect(self._pause_sd_inline)
            tile.volume_changed.connect(self._on_tile_volume_changed)
            tile.maximize_requested.connect(self._toggle_maximize)
            tile.playback_requested.connect(self._open_sd_playback)
            tile.close_requested.connect(self._remove_stream)
            tile.quality_requested.connect(self._switch_quality)
            tile.ptz_requested.connect(self._send_ptz)
            tile.ptz_open_requested.connect(self._toggle_ptz_overlay)
            tile.power_requested.connect(self._send_power)
            tile.toast_requested.connect(self.toast)
            tile.loading_progress_changed.connect(self._on_tile_loading_progress)
            self.tile_map[sid] = tile
        if self.playback_bar_visible and not self.immersive and not self.playback_drawer.isVisible():
            self.playback_drawer.setVisible(True)
            if not self._sd_poll_timer.isActive():
                self._sd_poll_timer.start()
            self._sync_topbar()
        if render:
            self._save_prefs()
            self.render_stage()
            self._render_camera_list()

    def _remove_stream(self, sid: str) -> None:
        self._sd_control_gen[sid] = self._sd_control_gen.get(sid, 0) + 1
        self._sd_control_pending.pop(sid, None)
        self._sd_positions.pop(sid, None)
        source = self._sd_direct_sources.pop(sid, "")
        if sid in self.active_streams:
            self.active_streams.remove(sid)
        if self.maximized_stream == sid:
            self.maximized_stream = None
        if self._last_interacted_sid == sid:
            self._last_interacted_sid = None
        if hasattr(self, "ptz_overlay") and self.ptz_overlay.isVisible() and self.ptz_overlay.stream_id == sid:
            self._close_ptz_overlay()
        tile = self.tile_map.pop(sid, None)
        if tile:
            tile.shutdown_player()
            tile.setParent(None)
            tile.deleteLater()
        if source:
            self._discard_sd_source(source)
        self._save_prefs()
        self.render_stage()
        self._render_camera_list()

    def _open_cloud_events_dialog(self, cam: Dict[str, Any]) -> None:
        uid = str(self.account_combo.currentData() or "")
        if not uid:
            self.toast("请先登录小米账号")
            return
        dlg = CloudEventsDialog(cam, uid=uid, region=self.region, volume=self.volume, parent=self)
        try:
            qt_exec(dlg)
        finally:
            dlg._cleanup()
            dlg.deleteLater()

    def _on_cam_card_click(self, ev: Any, sid: str) -> None:
        cam = next((c for c in self.cameras if c["stream_id"] == sid), None)
        if _is_doorbell_camera(cam):
            if ev.button() == Qt.MouseButton.RightButton:
                menu = QMenu(self)
                a_ev = menu.addAction("查看门铃录像")
                if qt_exec(menu, event_global_pos(ev).toPoint()) == a_ev and cam:
                    self._open_cloud_events_dialog(cam)
            elif ev.button() == Qt.MouseButton.LeftButton and cam:
                self._open_cloud_events_dialog(cam)
            return
        if ev.button() == Qt.MouseButton.RightButton:
            menu = QMenu(self)
            did = str((cam or {}).get("did") or "")
            is_dual = bool((cam or {}).get("dual_lens"))
            a_dual = None
            if sid in self.active_streams:
                a_main = menu.addAction("设为主屏") if self.active_streams[0] != sid else None
                a_ev = menu.addAction("查看云端事件录像") if cam else None
                if did:
                    menu.addSeparator()
                    a_dual = menu.addAction("隐藏双摄第 2 镜头" if is_dual else "启用双摄第 2 镜头（固定通道）")
                menu.addSeparator()
                a_rem = menu.addAction("移出监控画面")
                chosen = qt_exec(menu, event_global_pos(ev).toPoint())
                if a_main is not None and chosen == a_main:
                    self._promote_primary(sid)
                elif a_ev is not None and chosen == a_ev and cam:
                    self._open_cloud_events_dialog(cam)
                elif a_dual is not None and chosen == a_dual and did:
                    self._toggle_dual_lens(did, not is_dual)
                elif chosen == a_rem:
                    self._remove_stream(sid)
            else:
                a_add = menu.addAction("加入监控画面")
                a_main = menu.addAction("加入并设为主屏")
                a_ev = menu.addAction("查看云端事件录像") if cam else None
                if did:
                    menu.addSeparator()
                    a_dual = menu.addAction("隐藏双摄第 2 镜头" if is_dual else "启用双摄第 2 镜头（固定通道）")
                chosen = qt_exec(menu, event_global_pos(ev).toPoint())
                if chosen == a_add:
                    if self.layout_mode == "grid-1" and self.active_streams:
                        self._remove_stream(self.active_streams[0])
                    self._add_stream(sid)
                elif chosen == a_main:
                    self._select_as_primary(sid)
                elif a_ev is not None and chosen == a_ev and cam:
                    self._open_cloud_events_dialog(cam)
                elif a_dual is not None and chosen == a_dual and did:
                    self._toggle_dual_lens(did, not is_dual)
            return
        if ev.button() == Qt.MouseButton.LeftButton:
            if sid not in self.active_streams:
                if self.layout_mode == "grid-1" and self.active_streams:
                    self._remove_stream(self.active_streams[0])
                self._add_stream(sid)
            elif self.maximized_stream and self.maximized_stream != sid:
                self.maximized_stream = sid
                self.render_stage(animate=True, raise_sid=sid)
            else:
                tile = self.tile_map.get(sid)
                if tile is not None:
                    tile.flash_focus()

    def _select_as_primary(self, sid: str) -> None:
        """Clicking any camera (sidebar or video tile) makes it the primary screen."""
        if sid not in self.active_streams:
            if self.layout_mode == "grid-1" and self.active_streams:
                self._remove_stream(self.active_streams[0])
            self._add_stream(sid, render=False)
            if len(self.active_streams) > 1:
                self._promote_primary(sid)
            else:
                self._save_prefs()
                self.render_stage()
                self._render_camera_list()
            return
        if self.maximized_stream and self.maximized_stream != sid:
            self.maximized_stream = sid
            self._promote_primary(sid)
            return
        self._promote_primary(sid)

    def _toggle_camera(self, sid: str) -> None:
        self._select_as_primary(sid)

    def _promote_primary(self, sid: str) -> None:
        if sid not in self.active_streams:
            return
        idx = self.active_streams.index(sid)
        if idx == 0:
            return
        old = self.active_streams[0]
        self.active_streams[0] = sid
        self.active_streams[idx] = old
        self._save_prefs()
        self.render_stage(animate=True, raise_sid=sid)
        self._render_camera_list()
        if self.smart_quality:
            self._switch_quality(sid, "hd", notify=False)
            self._switch_quality(old, "sd", notify=False)
        if self.playback_drawer.isVisible() and self.playback_drawer.source == "sd":
            self._sync_playback_bar_focus(sid, fetch_if_missing=True)
        cam = next((c for c in self.cameras if c["stream_id"] == sid), None)
        self.toast(f"已将「{cam['name'] if cam else sid}」切到主屏")

    def _toggle_maximize(self, sid: str) -> None:
        self.maximized_stream = None if self.maximized_stream == sid else sid
        self.render_stage(animate=True, raise_sid=sid)
        if self.playback_drawer.isVisible() and self.playback_drawer.source == "sd":
            target = self.maximized_stream or self._preferred_playback_sid()
            if target:
                self._sync_playback_bar_focus(target, fetch_if_missing=True)

    def _compute_stage_rects(self, w: int, h: int) -> Dict[str, QRect]:
        rects: Dict[str, QRect] = {}
        if w <= 2 or h <= 2 or not self.active_streams:
            return rects

        if self.maximized_stream and self.maximized_stream in self.tile_map:
            rects[self.maximized_stream] = QRect(0, 0, w, h)
            return rects

        pad = 4
        gap = 4
        iw = max(80, w - pad * 2)
        ih = max(60, h - pad * 2)
        is_hero = self.layout_mode in ("hero-lr", "hero-tb")
        if is_hero:
            sids = [s for s in self.active_streams if s in self.tile_map]
            if not sids:
                return rects
            if len(sids) == 1:
                rects[sids[0]] = QRect(pad, pad, iw, ih)
                return rects
            sec = sids[1:]
            n_sec = len(sec)
            if self.layout_mode == "hero-lr":
                main_w = int((iw - gap) * 0.74)
                sec_w = max(80, iw - gap - main_w)
                rects[sids[0]] = QRect(pad, pad, main_w, ih)
                cell_h = (ih - gap * (n_sec - 1)) / n_sec
                for i, sid in enumerate(sec):
                    y0 = pad + int(round(i * (cell_h + gap)))
                    y1 = pad + ih if i == n_sec - 1 else pad + int(round((i + 1) * cell_h + i * gap))
                    rects[sid] = QRect(pad + main_w + gap, y0, sec_w, max(60, y1 - y0))
            else:
                main_h = int((ih - gap) * 0.74)
                sec_h = max(80, ih - gap - main_h)
                rects[sids[0]] = QRect(pad, pad, iw, main_h)
                cell_w = (iw - gap * (n_sec - 1)) / n_sec
                for i, sid in enumerate(sec):
                    x0 = pad + int(round(i * (cell_w + gap)))
                    x1 = pad + iw if i == n_sec - 1 else pad + int(round((i + 1) * cell_w + i * gap))
                    rects[sid] = QRect(x0, pad + main_h + gap, max(80, x1 - x0), sec_h)
            return rects

        count = len(self.active_streams)
        if self.layout_mode == "grid-1":
            cols, limit = 1, 1
        elif self.layout_mode == "grid-4":
            cols, limit = 2, 4
        elif self.layout_mode == "grid-9":
            cols, limit = 3, 9
        else:
            cols = 1 if count == 1 else (2 if count <= 4 else (3 if count <= 9 else 4))
            limit = 16

        visible = [s for s in self.active_streams[:limit] if s in self.tile_map]
        if not visible:
            return rects
        rows = max(1, (len(visible) + cols - 1) // cols)
        cell_w = (iw - gap * (cols - 1)) / cols
        cell_h = (ih - gap * (rows - 1)) / rows
        for i, sid in enumerate(visible):
            r = i // cols
            c = i % cols
            x0 = pad + int(round(c * (cell_w + gap)))
            x1 = pad + iw if c == cols - 1 else pad + int(round((c + 1) * cell_w + c * gap))
            y0 = pad + int(round(r * (cell_h + gap)))
            y1 = pad + ih if r == rows - 1 else pad + int(round((r + 1) * cell_h + r * gap))
            rects[sid] = QRect(x0, y0, max(80, x1 - x0), max(60, y1 - y0))
        return rects

    def _initial_camera_streams(self, cams: List[Dict[str, Any]], saved: Optional[List[str]] = None) -> List[str]:
        live_cams = [c for c in cams if not _is_doorbell_camera(c)] or cams
        available = {c["stream_id"] for c in live_cams}
        valid_saved = [sid for sid in (self.saved_streams if saved is None else saved) if sid in available]
        if valid_saved:
            return valid_saved
        # Cloud online flags can be stale; still show standby cards when all say offline.
        candidates = [c for c in live_cams if c.get("online", True)] or live_cams
        return [c["stream_id"] for c in candidates][:4]

    def _empty_stage_action(self) -> None:
        if self.cameras:
            for sid in self._initial_camera_streams(self.cameras):
                self._add_stream(sid, render=False)
            self.render_stage()
            self._render_camera_list()
        elif self.boot_state == BootState.ENGINE_FAILED:
            self._start_engine()
        elif self.account_combo.currentData():
            self.load_cameras()
        else:
            self.open_login_dialog()

    def render_stage(self, animate: bool = False, raise_sid: Optional[str] = None) -> None:
        self._sync_all_playback_button()
        if self._stage_anim is not None:
            self._stage_anim.stop()
            self._stage_anim.deleteLater()
            self._stage_anim = None

        w = self.stage.width()
        h = self.stage.height()

        if not self.active_streams:
            for tile in self.tile_map.values():
                tile.hide()
            if self._empty_stage_box is None:
                box = QWidget(self.stage)
                bl = QVBoxLayout(box)
                bl.setAlignment(Qt.AlignmentFlag.AlignCenter)
                bl.setSpacing(12)
                self._empty_title = QLabel("CamDeck")
                self._empty_title.setStyleSheet(f"font-size:20px;font-weight:600;color:{tc('ink')};background:transparent;")
                self._empty_title.setAlignment(Qt.AlignmentFlag.AlignCenter)
                self._empty_pct_lbl = QLabel("0%")
                self._empty_pct_lbl.setAlignment(Qt.AlignmentFlag.AlignCenter)
                self._empty_pct_lbl.setVisible(False)
                self._empty_progress_bar = QProgressBar(box)
                self._empty_progress_bar.setRange(0, 100)
                self._empty_progress_bar.setValue(0)
                self._empty_progress_bar.setTextVisible(False)
                self._empty_progress_bar.setFixedSize(220, 5)
                self._empty_progress_bar.setVisible(False)
                self._empty_message = QLabel()
                self._empty_message.setStyleSheet(f"color:{tc('ink3')};font-size:12px;background:transparent;")
                self._empty_message.setAlignment(Qt.AlignmentFlag.AlignCenter)
                self._empty_action = QPushButton()
                self._empty_action.setObjectName("emptyStageAction")
                self._empty_action.setProperty("primary", True)
                self._empty_action.setFixedSize(210, 36)
                self._empty_action.clicked.connect(self._empty_stage_action)
                bl.addWidget(self._empty_title)
                bl.addWidget(self._empty_pct_lbl)
                bl.addWidget(self._empty_progress_bar, alignment=Qt.AlignmentFlag.AlignCenter)
                bl.addWidget(self._empty_message)
                bl.addWidget(self._empty_action, alignment=Qt.AlignmentFlag.AlignCenter)
                self._empty_stage_box = box
                self._style_empty_progress()
            loading = self.boot_state in (BootState.STARTING_ENGINE, BootState.FAST_BOOTING, BootState.SYNCING_CLOUD)
            self._empty_pct_lbl.setVisible(loading)
            self._empty_progress_bar.setVisible(loading)
            if loading:
                pct = max(0, min(100, self._boot_pct))
                self._empty_pct_lbl.setText(f"{pct}%")
                self._empty_progress_bar.setValue(pct)
                message = self._boot_stage_text or "正在加载摄像机…"
                action = f"正在加载 {pct}%"
            elif self.cameras:
                message, action = "尚未添加监控画面，点击下方选择摄像机", "显示摄像机画面"
            elif self.boot_state == BootState.ENGINE_FAILED:
                message, action = "服务启动失败，请重试", "重试连接"
            elif self.account_combo.currentData():
                message, action = "当前账号暂无可用摄像机，可重新加载或在设置中检查地区", "重新加载摄像机"
            else:
                message, action = "登录小米账号后即可选择摄像机", "登录小米账号"
            self._empty_message.setText(message)
            self._empty_action.setText(action)
            self._empty_action.setEnabled(not loading)
            self._empty_stage_box.setGeometry(0, 0, max(1, w), max(1, h))
            self._empty_stage_box.show()
            return

        if self._empty_stage_box is not None:
            self._empty_stage_box.hide()

        rects = self._compute_stage_rects(w, h)
        is_hero = self.layout_mode in ("hero-lr", "hero-tb")

        # Update primary border & hide non-visible tiles WITHOUT ever reparenting!
        for sid, tile in self.tile_map.items():
            if tile.parent() is not self.stage:
                tile.setParent(self.stage)
            if sid not in rects:
                tile.hide()
                continue
            if self.maximized_stream == sid:
                tile.set_primary_ui(True, False)
            else:
                idx = self.active_streams.index(sid) if sid in self.active_streams else -1
                primary = (idx == 0)
                tile.set_primary_ui(primary, (not primary) and is_hero)

        # On macOS (Qt QOpenGLWidget), 60fps OutCubic geometry glide is crisp.
        # On Windows (native Win32 child HWNDs), use atomic instant geometry updates to prevent
        # cascading frame trails and DXGI SwapChain resize thrashing.
        use_geo_anim = bool(animate and self.smooth_anim and not IS_WIN and w > 40 and h > 40)
        group = QParallelAnimationGroup(self) if use_geo_anim else None

        if not use_geo_anim:
            self.stage.setUpdatesEnabled(False)

        for sid, target_rect in rects.items():
            tile = self.tile_map.get(sid)
            if not tile:
                continue
            was_visible = tile.isVisible() and tile.width() > 20 and tile.height() > 20
            if group is not None and was_visible and tile.geometry() != target_rect:
                anim = QPropertyAnimation(tile, b"geometry", group)
                anim.setDuration(220)
                anim.setEasingCurve(QEasingType.OutCubic)
                anim.setStartValue(tile.geometry())
                anim.setEndValue(target_rect)
                if group.animationCount() == 0:
                    anim.valueChanged.connect(lambda _v: self.stage.update())
                group.addAnimation(anim)
            else:
                if tile.geometry() != target_rect:
                    tile.setGeometry(target_rect)
                if not tile.isVisible():
                    tile.show()

        if raise_sid and raise_sid in self.tile_map and self.tile_map[raise_sid].isVisible():
            self.tile_map[raise_sid].raise_()

        if not use_geo_anim:
            self.stage.setUpdatesEnabled(True)
            self.stage.update()
            if IS_WIN:
                for sid in rects:
                    t = self.tile_map.get(sid)
                    if t and t.win_surface is not None:
                        t.ensure_hwnd_synced()
                    if t and t._loading_overlay.isVisible():
                        t._loading_overlay.setGeometry(t.video_holder.rect())
                        t._loading_overlay.raise_()
                        t._loading_overlay.update()

        if group is not None and group.animationCount() > 0:
            def _on_anim_done() -> None:
                self.stage.update()
                if IS_WIN:
                    for sid in rects:
                        t = self.tile_map.get(sid)
                        if t and t.win_surface is not None:
                            t.ensure_hwnd_synced()
                if hasattr(self, "ptz_overlay") and self.ptz_overlay.isVisible():
                    self._reposition_ptz_overlay()

            group.finished.connect(_on_anim_done)
            self._stage_anim = group
            group.start()
        elif group is not None:
            group.deleteLater()
        self.stage.update()
        if hasattr(self, "ptz_overlay") and self.ptz_overlay.isVisible():
            self._reposition_ptz_overlay()

    def _set_layout(self, mode: str) -> None:
        if mode not in ("grid-4", "hero-lr", "hero-tb", "grid-1", "grid-9"):
            return
        self.layout_mode = mode
        self.maximized_stream = None
        self._sync_topbar()
        self._save_prefs()
        self.render_stage(animate=True)
        self._render_camera_list()

    def _apply_smart_quality_to_active(self) -> None:
        if not self.active_streams:
            return
        is_hero = self.layout_mode in ("hero-lr", "hero-tb")
        for idx, sid in enumerate(self.active_streams):
            cam = next((c for c in self.cameras if c["stream_id"] == sid), None)
            if not cam:
                continue
            if self.smart_quality:
                desired = "hd" if (idx == 0 or (not is_hero and len(self.active_streams) <= 2)) else "sd"
            else:
                desired = "hd"
            if cam.get("subtype") != desired:
                self._switch_quality(sid, desired, notify=False)

    def _switch_quality(self, sid: str, subtype: str, notify: bool = True) -> None:
        cam = next((c for c in self.cameras if c["stream_id"] == sid), None)
        if not cam or not cam.get("base_url"):
            return
        if subtype not in ("hd", "sd", "auto"):
            return
        tile = self.tile_map.get(sid)
        if (tile and tile._sd_playback_mode) or sid in self._sd_control_busy:
            if notify:
                self.toast("请先返回实时画面，再切换清晰度")
            return

        gen = self._quality_gen.get(sid, 0) + 1
        self._quality_gen[sid] = gen
        prev_sub = cam.get("subtype", "hd")

        def _build_url(sub: str) -> str:
            u = urllib.parse.urlparse(cam["base_url"])
            q = urllib.parse.parse_qs(u.query, keep_blank_values=True)
            if sub == "auto":
                q.pop("subtype", None)
            else:
                q["subtype"] = ["4" if sub == "hd" else sub]
            q.pop("audio", None)
            ac_hint = str(cam.get("acodec") or "").strip()
            if ac_hint:
                q["acodec"] = [ac_hint]
            return urllib.parse.urlunparse((u.scheme, u.netloc, u.path, u.params, urllib.parse.urlencode(q, doseq=True), u.fragment))

        def _job() -> str:
            with self._stream_reg_lock:
                # Re-check generation INSIDE the lock so superseded rapid switches never race against go2rtc!
                if self._quality_gen.get(sid) != gen:
                    return prev_sub
                new_url = _build_url(subtype)
                del_qs = urllib.parse.urlencode({"src": sid})
                self.go2rtc.api_request(f"/api/streams?{del_qs}", method="DELETE")
                patch_qs = urllib.parse.urlencode({"name": sid, "src": new_url})
                code, _, _ = self.go2rtc.api_request(f"/api/streams?{patch_qs}", method="PATCH")
                if not (200 <= code < 300):
                    rb_qs = urllib.parse.urlencode({"name": sid, "src": _build_url(prev_sub)})
                    self.go2rtc.api_request(f"/api/streams?{rb_qs}", method="PATCH")
                    raise RuntimeError(f"HTTP {code}")
                return subtype

        def _ok(sub: str) -> None:
            if self._quality_gen.get(sid) != gen:
                return
            tile = self.tile_map.get(sid)
            if tile:
                tile.update_quality_badge(sub)
                tile.reconnect()
            if notify:
                self.toast(f"已切换清晰度为 {'默认' if sub == 'auto' else sub.upper()}")

        def _err(e: str) -> None:
            if self._quality_gen.get(sid) != gen:
                return
            if notify:
                self.toast(f"切换清晰度失败: {e}")

        self._run_bg(_job, _ok, _err)

    def _toggle_dual_lens(self, did: str, enable: bool) -> None:
        if self._closing or not did:
            return
        with backend._CONFIG_LOCK:
            cfg = backend.load_config()
            meta = cfg.setdefault("camera_meta", {})
            entry = meta.setdefault(did, {})
            entry["dual_lens"] = bool(enable)
            new_cams = backend.expand_dual_lens_cameras(self.cameras, meta)
            cfg["cached_cameras"] = new_cams
            backend.save_config(cfg)

        ch2_sid = f"cam_{did}_ch2"
        if not enable and ch2_sid in self.active_streams:
            self._remove_stream(ch2_sid)

        self.cameras = new_cams
        cam_by_sid = {c["stream_id"]: c for c in new_cams if c.get("stream_id")}
        for s, tile in list(self.tile_map.items()):
            fresh = cam_by_sid.get(s)
            if fresh is not None:
                tile.update_camera_meta(fresh)
        self._render_camera_list()

        if enable:
            ch2_cam = cam_by_sid.get(ch2_sid)
            if ch2_cam is not None:
                smart_q = self.smart_quality
                is_hero = self.layout_mode in ("hero-lr", "hero-tb")

                def _reg_ch2() -> None:
                    self._sync_go2rtc_streams([ch2_cam], list(self.active_streams) + [ch2_sid], smart_q, is_hero)

                def _after_reg(_: Any) -> None:
                    if self._closing:
                        return
                    if ch2_sid not in self.active_streams and self.layout_mode != "grid-1":
                        self._add_stream(ch2_sid)
                    self.toast("已启用双摄第 2 镜头（固定通道）")

                self._run_bg(_reg_ch2, _after_reg, lambda e: self.toast(f"启用第 2 镜头失败: {e}"))
        else:
            def _del_ch2() -> None:
                qs = urllib.parse.urlencode({"src": ch2_sid})
                self.go2rtc.api_request(f"/api/streams?{qs}", method="DELETE", timeout=3)

            self._run_bg(_del_ch2, lambda _: None, lambda _: None)
            self.toast("已隐藏双摄第 2 镜头")

    def _toggle_ptz_overlay(self, sid: str = "") -> None:
        target_sid = sid or self.playback_drawer.current_sid() or self._preferred_playback_sid()
        if not target_sid:
            self.toast("请先选择一台摄像机")
            return
        cam = next((c for c in self.cameras if c.get("stream_id") == target_sid), None)
        if not cam:
            return
        if cam.get("ptz") is False and cam.get("did"):
            ptz_mate = next(
                (c for c in self.cameras if c.get("did") == cam.get("did") and c.get("ptz", True)),
                None,
            )
            if ptz_mate is not None:
                target_sid = str(ptz_mate["stream_id"])
                cam = ptz_mate
            else:
                self.toast("该镜头为固定镜头，不支持云台转动")
                return
        if self.ptz_overlay.isVisible() and self.ptz_overlay.stream_id == target_sid:
            self._close_ptz_overlay()
            return
        self.ptz_overlay.set_target(target_sid, str(cam.get("name") or target_sid))
        self.ptz_overlay.refresh_theme()
        self._reposition_ptz_overlay()
        self.ptz_overlay.show()
        self.ptz_overlay.raise_()
        self.playback_drawer._style_sd_ptz_btn(True)

    def _close_ptz_overlay(self) -> None:
        if not hasattr(self, "ptz_overlay"):
            return
        if self.ptz_overlay.isVisible():
            self.ptz_overlay.joystick.reset_to_center()
            self.ptz_overlay.hide()
        self.playback_drawer._style_sd_ptz_btn(False)

    def _reposition_ptz_overlay(self) -> None:
        if not hasattr(self, "ptz_overlay"):
            return
        ow, oh = self.ptz_overlay.width(), self.ptz_overlay.height()
        margin = 14
        stage_tl = self.stage.mapToGlobal(QPoint(0, 0))
        stage_w = max(ow + margin * 2, self.stage.width())
        stage_h = max(oh + margin * 2, self.stage.height())
        anchor_x = stage_tl.x() + margin
        anchor_y = stage_tl.y() + stage_h - oh - margin
        tile = self.tile_map.get(self.ptz_overlay.stream_id)
        if tile is not None and tile.isVisible() and tile.width() >= ow + 24 and tile.video_holder.height() >= oh + 24:
            vh_tl = tile.video_holder.mapToGlobal(QPoint(0, 0))
            anchor_x = vh_tl.x() + margin
            anchor_y = vh_tl.y() + tile.video_holder.height() - oh - margin
        min_x = stage_tl.x() + 6
        max_x = max(min_x, stage_tl.x() + self.stage.width() - ow - 6)
        min_y = stage_tl.y() + 6
        max_y = max(min_y, stage_tl.y() + self.stage.height() - oh - 6)
        self.ptz_overlay.move(
            max(min_x, min(max_x, int(anchor_x))),
            max(min_y, min(max_y, int(anchor_y))),
        )

    def _send_ptz(self, sid: str, direction: str) -> None:
        if self._closing or not sid or not direction:
            return
        self._ptz_pending[sid] = str(direction)
        self._drain_ptz(sid)

    def _drain_ptz(self, sid: str) -> None:
        if self._closing or sid in self._ptz_busy:
            return
        direction = self._ptz_pending.pop(sid, None)
        if not direction:
            return
        cam = next((c for c in self.cameras if c.get("stream_id") == sid), None)
        did = str((cam or {}).get("did") or "")
        if not did:
            return
        uid = str(self.account_combo.currentData() or "")
        region = self.region
        self._ptz_busy.add(sid)

        def _job() -> None:
            qs = urllib.parse.urlencode({"did": did, "dir": direction})
            code, body, _ = self.go2rtc.api_request(f"/api/xiaomi/ptz?{qs}", method="POST", timeout=2.5)
            if code == 200:
                return
            # Fall back to MiCloud if the camera is paused/inactive (409) or an older engine lacks /api/xiaomi/ptz (404).
            if code in (404, 409) and uid:
                client = backend.get_micloud_client(uid)
                if client is not None:
                    try:
                        client.ptz_move(region, did, direction)
                        return
                    except Exception:
                        if code == 404:
                            raise
            if direction == "stop":
                return
            if code == 409:
                raise RuntimeError("请先播放画面再控制云台")
            msg = body.decode("utf-8", errors="replace").strip() if body else ""
            raise RuntimeError(msg or f"云台暂不可用 ({code})")

        def _done(_res: Any = None, err: str = "") -> None:
            self._ptz_busy.discard(sid)
            if err and not self._closing and direction != "stop":
                self.toast(err)
            if not self._closing:
                self._drain_ptz(sid)

        self._run_bg(_job, lambda r: _done(r, ""), lambda e: _done(None, e))

    def _send_power(self, sid: str, on: bool) -> None:
        uid = str(self.account_combo.currentData() or "")
        cam = next((c for c in self.cameras if c["stream_id"] == sid), None)
        if not uid or not cam or not cam.get("did"):
            return

        def _job() -> None:
            client = backend.get_micloud_client(uid)
            if not client:
                raise RuntimeError("请先通过米家扫码登录获取云端控制权限")
            client.set_power(self.region, cam["did"], on)

        self._run_bg(
            _job,
            lambda _: self.toast("已发送唤醒指令" if on else "已发送休眠指令"),
            lambda e: self.toast(f"电源控制失败: {e}"),
        )

    def _snap_all(self) -> None:
        if not self.active_streams:
            self.toast("当前没有打开的监控画面")
            return
        ok = sum(1 for sid in self.active_streams if sid in self.tile_map and self.tile_map[sid].take_snapshot(silent=True))
        self.toast(f"已保存 {ok} 张截图")

    def _toggle_sidebar(self) -> None:
        if self.immersive:
            self._toggle_immersive()
            return
        self.sidebar.setVisible(not self.sidebar.isVisible())

    def _toggle_fullscreen(self) -> None:
        if self.window_mode == WindowMode.FULLSCREEN:
            self._set_window_mode(self._pre_fullscreen_mode)
        else:
            self._set_window_mode(WindowMode.FULLSCREEN)

    def _exit_modes(self) -> None:
        if self._drag_reorder_sid is not None:
            self._cancel_drag_reorder()
            return
        if hasattr(self, "ptz_overlay") and self.ptz_overlay.isVisible():
            self._close_ptz_overlay()
            return
        if self.immersive:
            self._toggle_immersive()
        elif self.window_mode == WindowMode.FULLSCREEN:
            self._set_window_mode(self._pre_fullscreen_mode)
        elif self.maximized_stream:
            self.maximized_stream = None
            self.render_stage(animate=True)
        elif self.playback_drawer.isVisible() and self.playback_drawer.source != "sd":
            self.playback_drawer._switch_source("sd")
        elif self.playback_drawer.isVisible() and self.playback_drawer._sd_is_playback:
            sid = self.playback_drawer.current_sid()
            if sid:
                self._return_to_live(sid)

    def _finalize_active_recordings_for_close(self) -> bool:
        """Stop and flush all active tile recorders concurrently before waiting on unrelated background workers."""
        if getattr(self, "_close_recordings_flushed", False):
            return False
        self._close_recordings_flushed = True
        active_tiles = [t for t in list(self.tile_map.values()) if t.recording]
        if not active_tiles:
            return False
        # Phase 1: signal every recorder to interrupt sockets concurrently so N tiles do not block 2N seconds.
        recorders: List[Any] = []
        for t in active_tiles:
            rec = getattr(t, "_recorder", None)
            if rec is not None:
                recorders.append(rec)
                if hasattr(rec, "request_stop"):
                    try:
                        rec.request_stop()
                    except Exception:
                        pass
        # Phase 2: join each tile recorder and wait briefly for mp4 temp-file publication.
        for t in active_tiles:
            try:
                t._stop_recorder()
            except Exception:
                pass
            t.recording = False
        for rec in recorders:
            done_ev = getattr(rec, "done_ev", None)
            if done_ev is not None:
                try:
                    done_ev.wait(timeout=1.0)
                except Exception:
                    pass
        return True

    def closeEvent(self, event: Any) -> None:
        # Instant perceived close (<50ms): hide window immediately, finalize any active recording
        # BEFORE waiting on network workers, kill go2rtc so RTSP sockets EOF instantly, and tear down cleanly!
        self._closing = True
        self._ptz_pending.clear()
        self._close_ptz_overlay()
        self._cancel_drag_reorder()
        self._boot_progress_timer.stop()
        self._sd_poll_timer.stop()
        self._sd_control_pending.clear()
        self.hide()

        had_rec_now = self._finalize_active_recordings_for_close()
        if had_rec_now:
            self._close_had_recording = True

        def _worker_running(w: Any) -> bool:
            try:
                return bool(w.isRunning())
            except RuntimeError:
                return False

        # Keep Qt's event loop alive briefly until network workers finish, with a 2.5s hard cap
        # so a stalled 30s cloud request never leaves a hidden zombie process behind.
        running_workers = [worker for worker in list(self.workers) if _worker_running(worker)]
        if running_workers and not getattr(self, "_close_force_exit", False):
            if not getattr(self, "_close_wait_connected", False):
                self._close_wait_connected = True
                for worker in running_workers:
                    try:
                        worker.finished.connect(lambda: QTimer.singleShot(0, self.close))
                    except RuntimeError:
                        pass

                def _force_close_timeout() -> None:
                    if not self._closing or getattr(self, "_close_completed", False):
                        return
                    if not any(_worker_running(w) for w in list(self.workers)):
                        return
                    self._close_force_exit = True
                    self._finalize_active_recordings_for_close()
                    try:
                        self._save_prefs()
                    except Exception:
                        pass
                    try:
                        self.go2rtc.stop()
                    except Exception:
                        pass
                    os._exit(0)

                timer = QTimer(self)
                timer.setSingleShot(True)
                timer.timeout.connect(_force_close_timeout)
                timer.start(2500)
                self._close_force_timer = timer
            event.ignore()
            return
        self._close_completed = True
        close_timer = getattr(self, "_close_force_timer", None)
        if close_timer is not None:
            close_timer.stop()
        QApplication.processEvents()
        try:
            self._save_prefs()
        except Exception:
            pass

        tiles = list(self.tile_map.values())
        self.tile_map.clear()
        has_recording = bool(getattr(self, "_close_had_recording", False))
        for t in tiles:
            t._transition_state(TileState.DESTROYED, bump_gen=True)
            t.poll_timer.stop()
            t.stats_timer.stop()
            t.retry_timer.stop()
            if t.recording:
                has_recording = True
                try:
                    t._stop_recorder()
                except Exception:
                    pass
                t.recording = False

        # Kill go2rtc immediately so all libmpv RTSP readers unblock at once
        self.go2rtc.stop()

        if has_recording:
            time.sleep(0.25)

        if IS_WIN:
            # On Windows, tearing down 4 D3D11 libmpv contexts serially stalls 6-12s;
            # OS reclaims all D3D11/GDI/socket handles instantaneously on clean process exit!
            event.accept()
            os._exit(0)

        # OpenGL render contexts must be freed on the GUI thread with their context current.
        # Only the remaining mpv core teardown can run in parallel.
        for tile in tiles:
            if tile.gl_surface is not None:
                tile.gl_surface.cleanup_gl()

        import threading
        def _destroy_one(tile: CameraTileWidget) -> None:
            try:
                if tile.player:
                    tile.player.destroy()
                    tile.player = None
            except Exception:
                pass

        threads = [threading.Thread(target=_destroy_one, args=(t,), daemon=True) for t in tiles]
        for th in threads:
            th.start()
        for th in threads:
            th.join(timeout=0.35)
        event.accept()


def _configure_hidpi_before_qapp() -> None:
    """Enable true Per-Monitor V2 DPI awareness on Windows and exact fractional scaling on 4K displays."""
    if IS_WIN:
        try:
            import ctypes

            # DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 (-4) prevents DWM bitmap upscaling on 4K monitors
            if not ctypes.windll.user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4)):
                ctypes.windll.shcore.SetProcessDpiAwareness(2)
        except Exception:
            try:
                import ctypes

                ctypes.windll.shcore.SetProcessDpiAwareness(2)
            except Exception:
                pass
    configure_qt_hidpi()


def main() -> None:
    is_headless = _setup_logging()
    _configure_hidpi_before_qapp()

    if IS_MAC:
        # Request macOS OpenGL 3.2 Core Profile for libmpv + VideoToolbox zero-copy rendering
        fmt = QSurfaceFormat()
        fmt.setProfile(QSurfaceProfile.CoreProfile)
        fmt.setVersion(3, 2)
        QSurfaceFormat.setDefaultFormat(fmt)

    def _excepthook(exc_type: Any, exc_val: Any, exc_tb: Any) -> None:
        tb_str = "".join(traceback.format_exception(exc_type, exc_val, exc_tb))
        print(tb_str, file=sys.stderr)
        if is_headless:
            _show_fatal_dialog("CamDeck 运行异常", f"{exc_val}\n\n详情见日志：{backend.LOG_DIR / 'desktop.log'}")

    sys.excepthook = _excepthook

    app = QApplication(sys.argv)
    app.setApplicationName("CamDeck")
    app_font = app.font()
    app_font.setStyleStrategy(QFontStyleStrategy.PreferAntialias | QFontStyleStrategy.PreferQuality)
    app.setFont(app_font)
    init_theme = str(backend.load_config().get("desktop_prefs", {}).get("theme", "dark") or "dark")
    if init_theme not in ("dark", "light"):
        init_theme = "dark"
    global CURRENT_THEME
    CURRENT_THEME = init_theme
    app.setStyleSheet(build_app_qss(init_theme))

    win = MainWindow()
    atexit.register(win.go2rtc.stop)
    win.show()
    sys.exit(qt_exec(app))


if __name__ == "__main__":
    main()
