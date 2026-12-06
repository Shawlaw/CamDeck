#!/usr/bin/env python3
"""Unified PySide6 (Qt6, 64-bit / macOS) + PySide2 (Qt5, 32-bit Windows x86) compatibility layer.

Lets CamDeck's desktop client run from a single codebase on both:
- 64-bit Windows / macOS using PySide6 (Qt6)
- 32-bit Windows 10/11 (x86) using PySide2 (Qt 5.15.2, LGPL)
"""

from __future__ import annotations

import os
import platform
from pathlib import Path
from typing import Any, Callable, Dict, Optional

IS_MAC = platform.system() == "Darwin"


def configure_qt_plugin_path(base_dir: Path) -> None:
    """Point QT_PLUGIN_PATH at bundled Windows embedded site-packages before importing Qt."""
    if os.environ.get("QT_PLUGIN_PATH"):
        return
    sp = base_dir / "runtime" / "python" / "Lib" / "site-packages"
    for pkg in ("PySide6", "PySide2"):
        plugins = sp / pkg / "plugins"
        if plugins.exists():
            os.environ["QT_PLUGIN_PATH"] = str(plugins)
            return


configure_qt_plugin_path(Path(__file__).resolve().parent)


class _EnumGroupProxy:
    """Resolve scoped Qt6 enum lookup (Class.Group.Member) with automatic Qt5 flat fallback (Class.Member)."""

    def __init__(self, owner: Any, group_name: str) -> None:
        self._owner = owner
        self._group_name = group_name
        self._group = getattr(owner, group_name, None)

    def __getattr__(self, name: str) -> Any:
        grp = self._group
        if grp is not None and hasattr(grp, name):
            return getattr(grp, name)
        return getattr(self._owner, name)

    def __call__(self, *args: Any, **kwargs: Any) -> Any:
        if self._group is not None:
            return self._group(*args, **kwargs)
        raise TypeError(f"{self._owner!r}.{self._group_name} is not callable")


_QT_ENUM_GROUPS = frozenset(
    {
        "AlignmentFlag",
        "ApplicationAttribute",
        "AspectRatioMode",
        "BrushStyle",
        "ConnectionType",
        "ContextMenuPolicy",
        "CursorShape",
        "Edge",
        "FocusPolicy",
        "GlobalColor",
        "HighDpiScaleFactorRoundingPolicy",
        "Key",
        "KeyboardModifier",
        "MouseButton",
        "Orientation",
        "PenCapStyle",
        "PenJoinStyle",
        "PenStyle",
        "ScrollBarPolicy",
        "ShortcutContext",
        "TransformationMode",
        "WidgetAttribute",
        "WindowState",
        "WindowType",
    }
)


class _QtNamespaceCompat:
    """Qt namespace wrapper for PySide2 so Qt6 scoped accesses (Qt.AlignmentFlag.AlignCenter) never fail."""

    def __init__(self, raw_qt: Any) -> None:
        self._raw = raw_qt
        self._groups: Dict[str, _EnumGroupProxy] = {}

    def __getattr__(self, name: str) -> Any:
        if name in _QT_ENUM_GROUPS:
            grp = self._groups.get(name)
            if grp is None:
                grp = _EnumGroupProxy(self._raw, name)
                self._groups[name] = grp
            return grp
        return getattr(self._raw, name)


def _load_qt_backend() -> str:
    forced = os.environ.get("CAMDECK_QT_API", "").strip()
    order = [forced] if forced in ("PySide6", "PySide2") else ["PySide6", "PySide2"]
    last_exc: Optional[Exception] = None
    for name in order:
        try:
            __import__(name + ".QtWidgets")
            return name
        except Exception as exc:
            last_exc = exc
    if last_exc is not None:
        raise last_exc
    raise ImportError("Neither PySide6 nor PySide2 is installed")


QT_API: str = _load_qt_backend()
IS_QT5: bool = QT_API == "PySide2"

if QT_API == "PySide6":
    from PySide6.QtCore import (  # type: ignore[no-redef]
        QByteArray,
        QEasingCurve,
        QEvent,
        QParallelAnimationGroup,
        QPoint,
        QPointF,
        QPropertyAnimation,
        QRect,
        QRectF,
        QSize,
        Qt as _RawQt,
        QThread,
        QTimer,
        QVariantAnimation,
        Signal,
    )
    from PySide6.QtGui import (  # type: ignore[no-redef]
        QBrush,
        QColor,
        QCursor,
        QFont,
        QGuiApplication,
        QIcon,
        QIconEngine,
        QKeySequence,
        QLinearGradient,
        QPainter,
        QPainterPath,
        QPalette,
        QPen,
        QPixmap,
        QPolygonF,
        QRadialGradient,
        QShortcut,
        QSurfaceFormat,
    )
    from PySide6.QtWidgets import (  # type: ignore[no-redef]
        QAbstractSpinBox,
        QApplication,
        QCheckBox,
        QComboBox,
        QDialog,
        QFileDialog,
        QFrame,
        QGridLayout,
        QHBoxLayout,
        QInputDialog,
        QLabel,
        QLineEdit,
        QMainWindow,
        QMenu,
        QMessageBox,
        QPlainTextEdit,
        QProgressBar,
        QPushButton,
        QScrollArea,
        QSizePolicy,
        QSlider,
        QSplitter,
        QTabWidget,
        QTextEdit,
        QVBoxLayout,
        QWidget,
    )
    if IS_MAC:
        from PySide6.QtOpenGLWidgets import QOpenGLWidget  # type: ignore[no-redef]
    else:
        QOpenGLWidget = None  # type: ignore[assignment]
    Qt: Any = _RawQt
else:
    from PySide2.QtCore import (  # type: ignore[import-not-found,no-redef]
        QByteArray,
        QEasingCurve,
        QEvent,
        QParallelAnimationGroup,
        QPoint,
        QPointF,
        QPropertyAnimation,
        QRect,
        QRectF,
        QSize,
        Qt as _RawQt,
        QThread,
        QTimer,
        QVariantAnimation,
        Signal,
    )
    from PySide2.QtGui import (  # type: ignore[import-not-found,no-redef]
        QBrush,
        QColor,
        QCursor,
        QFont,
        QGuiApplication,
        QIcon,
        QIconEngine,
        QKeySequence,
        QLinearGradient,
        QPainter,
        QPainterPath,
        QPalette,
        QPen,
        QPixmap,
        QPolygonF,
        QRadialGradient,
        QSurfaceFormat,
    )
    from PySide2.QtWidgets import (  # type: ignore[import-not-found,no-redef]
        QAbstractSpinBox,
        QApplication,
        QCheckBox,
        QComboBox,
        QDialog,
        QFileDialog,
        QFrame,
        QGridLayout,
        QHBoxLayout,
        QInputDialog,
        QLabel,
        QLineEdit,
        QMainWindow,
        QMenu,
        QMessageBox,
        QPlainTextEdit,
        QProgressBar,
        QPushButton,
        QScrollArea,
        QShortcut,
        QSizePolicy,
        QSlider,
        QSplitter,
        QTabWidget,
        QTextEdit,
        QVBoxLayout,
        QWidget,
    )
    if IS_MAC:
        from PySide2.QtWidgets import QOpenGLWidget  # type: ignore[import-not-found,no-redef]
    else:
        QOpenGLWidget = None  # type: ignore[assignment]
    Qt = _QtNamespaceCompat(_RawQt)

# Scoped enum group proxies for non-Qt classes (zero C++ setattr, 100% safe on Qt5 & Qt6)
QEasingType = _EnumGroupProxy(QEasingCurve, "Type")
QEventType = _EnumGroupProxy(QEvent, "Type")
QFontStyleStrategy = _EnumGroupProxy(QFont, "StyleStrategy")
QFrameShape = _EnumGroupProxy(QFrame, "Shape")
QIconMode = _EnumGroupProxy(QIcon, "Mode")
QLineEditEchoMode = _EnumGroupProxy(QLineEdit, "EchoMode")
QRenderHint = _EnumGroupProxy(QPainter, "RenderHint")
QPaletteRole = _EnumGroupProxy(QPalette, "ColorRole")
QSizePolicyType = _EnumGroupProxy(QSizePolicy, "Policy")
QSurfaceProfile = _EnumGroupProxy(QSurfaceFormat, "OpenGLContextProfile")


def event_pos(ev: Any) -> QPointF:
    """Return local event position as QPointF across Qt6 (.position) and Qt5 (.localPos/.posF/.pos)."""
    fn = getattr(ev, "position", None)
    if callable(fn):
        return fn()
    fn = getattr(ev, "localPos", None)
    if callable(fn):
        return fn()
    fn = getattr(ev, "posF", None)
    if callable(fn):
        return fn()
    return QPointF(ev.pos())


def event_global_pos(ev: Any) -> QPointF:
    """Return global event position as QPointF across Qt6 (.globalPosition) and Qt5 (.screenPos/.globalPosF/.globalPos)."""
    fn = getattr(ev, "globalPosition", None)
    if callable(fn):
        return fn()
    fn = getattr(ev, "screenPos", None)
    if callable(fn):
        return fn()
    fn = getattr(ev, "globalPosF", None)
    if callable(fn):
        return fn()
    return QPointF(ev.globalPos())


def qt_exec(obj: Any, *args: Any) -> Any:
    """Invoke Qt6 .exec(...) or Qt5 .exec_(...) uniformly on QApplication, QDialog, and QMenu."""
    fn = getattr(obj, "exec", None)
    if callable(fn):
        return fn(*args)
    return obj.exec_(*args)


def bind_shortcut(parent: QWidget, key_seq: str, slot: Callable[..., Any]) -> QShortcut:
    """Create a QShortcut and connect its activated signal safely across PySide6 and PySide2."""
    sc = QShortcut(QKeySequence(key_seq), parent)
    sc.activated.connect(slot)
    return sc


def pixmap_load_bytes(pm: QPixmap, data: Any) -> bool:
    """Load encoded image bytes into a QPixmap cleanly on both PySide6 and PySide2."""
    if not data:
        return False
    if isinstance(data, (bytes, bytearray, memoryview)):
        return bool(pm.loadFromData(QByteArray(bytes(data))))
    return bool(pm.loadFromData(data))


def configure_qt_hidpi() -> None:
    """Enable Qt5 HiDPI scaling attributes (needed on PySide2) and PassThrough rounding (Qt 5.14+/Qt6)."""
    if IS_QT5:
        for attr_name in ("AA_EnableHighDpiScaling", "AA_UseHighDpiPixmaps"):
            attr = getattr(Qt, attr_name, None)
            if attr is not None:
                try:
                    QApplication.setAttribute(attr, True)
                except Exception:
                    pass
    try:
        QGuiApplication.setHighDpiScaleFactorRoundingPolicy(
            Qt.HighDpiScaleFactorRoundingPolicy.PassThrough
        )
    except Exception:
        pass


__all__ = [
    "QT_API",
    "IS_QT5",
    "QAbstractSpinBox",
    "QApplication",
    "QBrush",
    "QByteArray",
    "QCheckBox",
    "QColor",
    "QComboBox",
    "QCursor",
    "QDialog",
    "QEasingCurve",
    "QEasingType",
    "QEvent",
    "QEventType",
    "QFileDialog",
    "QFont",
    "QFontStyleStrategy",
    "QFrame",
    "QFrameShape",
    "QGridLayout",
    "QGuiApplication",
    "QHBoxLayout",
    "QIcon",
    "QIconEngine",
    "QIconMode",
    "QInputDialog",
    "QKeySequence",
    "QLabel",
    "QLineEdit",
    "QLineEditEchoMode",
    "QLinearGradient",
    "QMainWindow",
    "QMenu",
    "QMessageBox",
    "QOpenGLWidget",
    "QPainter",
    "QPainterPath",
    "QPalette",
    "QPaletteRole",
    "QParallelAnimationGroup",
    "QPen",
    "QPixmap",
    "QPlainTextEdit",
    "QPoint",
    "QPointF",
    "QPolygonF",
    "QProgressBar",
    "QPropertyAnimation",
    "QPushButton",
    "QRadialGradient",
    "QRect",
    "QRectF",
    "QRenderHint",
    "QScrollArea",
    "QShortcut",
    "QSize",
    "QSizePolicy",
    "QSizePolicyType",
    "QSlider",
    "QSplitter",
    "QSurfaceFormat",
    "QSurfaceProfile",
    "QTabWidget",
    "QTextEdit",
    "QThread",
    "QTimer",
    "QVBoxLayout",
    "QVariantAnimation",
    "QWidget",
    "Qt",
    "Signal",
    "bind_shortcut",
    "configure_qt_hidpi",
    "configure_qt_plugin_path",
    "event_global_pos",
    "event_pos",
    "pixmap_load_bytes",
    "qt_exec",
]
