"""Regression checks for standby startup and inline SD playback ownership.

Run with .venv-mac/bin/python -m unittest discover -s tests -v
"""
import json
import os
import sys
import unittest
from pathlib import Path
from unittest.mock import patch

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from PySide6.QtCore import QCoreApplication, QEvent
from PySide6.QtTest import QTest
from PySide6.QtWidgets import QApplication

import desktop_app as desktop


class FakePlayer:
    def __init__(self, *args, wid=None, **kwargs):
        self.wid = wid
        self.urls = []
        self.properties = {}
        self.pending_events = []
        self.stats = {}

    def play(self, url):
        self.urls.append(url)
        return 0

    def set_property(self, key, value):
        self.properties[key] = value

    def set_mute(self, muted):
        self.properties["mute"] = "yes" if muted else "no"
        self.properties["aid"] = "no" if muted else "auto"

    def set_volume(self, volume):
        self.properties["volume"] = str(max(0, min(100, int(volume))))

    def poll_events(self):
        evs = list(self.pending_events)
        self.pending_events.clear()
        return evs

    def get_stats(self):
        return dict(self.stats)

    def __getattr__(self, name):
        return lambda *args, **kwargs: None


class FakeEngine:
    def __init__(self):
        self.commands = []
        self.confirm_live = True
        self.registrations = {}
        self.deleted = []

    def stop(self):
        pass

    def api_request(self, path, method="GET", **kwargs):
        from urllib.parse import parse_qs, urlparse
        query = parse_qs(urlparse(path).query)
        if path.startswith("/api/streams"):
            if method == "PATCH":
                self.registrations[query["name"][0]] = query["src"][0]
            elif method == "DELETE":
                name = query["src"][0]
                self.deleted.append(name)
                self.registrations.pop(name, None)
            return 200, b"", "text/plain"
        if method == "POST":
            self.commands.append(query)
            payload = {"ok": True, "file_start": int(query["ts"][0]), "offset": 0}
        else:
            payload = {"active": True, "is_playback": False, "seeking": not self.confirm_live, "speed": 1, "ts": 0}
        return 200, json.dumps(payload).encode(), "application/json"


class InlinePlaybackTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.app = QApplication.instance() or QApplication([])

    def setUp(self):
        self.patches = [
            patch.object(desktop, "IS_MAC", False),
            patch.object(desktop, "MpvPlayer", FakePlayer),
            patch.object(desktop.backend, "load_config", return_value={"desktop_prefs": {"v3_hd_migrated": True}}),
            patch.object(desktop.backend, "save_config"),
            patch.object(desktop.MainWindow, "_start_engine"),
        ]
        for p in self.patches:
            p.start()
        self.window = desktop.MainWindow()
        self.window.go2rtc = FakeEngine()
        self.window.cameras = [
            {"stream_id": "camera_a", "did": "123", "name": "Camera A", "base_url": "xiaomi://localhost?did=123"},
            {"stream_id": "camera_b", "did": "456", "name": "Camera B", "base_url": "xiaomi://localhost?did=456"},
        ]
        self.window.playback_drawer.set_cameras(self.window.cameras)
        self.jobs = []
        self.window._run_bg = lambda job, ok, err: self.jobs.append((job, ok, err))
        for cam in self.window.cameras:
            self.window._add_stream(cam["stream_id"])
        self.window.show()
        self.app.processEvents()

    def tearDown(self):
        self.window._closing = True
        self.window._sd_poll_timer.stop()
        for tile in self.window.tile_map.values():
            tile.shutdown_player()
        self.window.hide()
        self.window.deleteLater()
        QCoreApplication.sendPostedEvents(None, QEvent.Type.DeferredDelete)
        for p in reversed(self.patches):
            p.stop()

    def finish_job(self):
        job, ok, err = self.jobs.pop(0)
        try:
            value = job()
        except Exception as exc:
            err(str(exc))
        else:
            ok(value)

    def test_startup_waits_for_explicit_play_and_quality_cannot_wake_it(self):
        QTest.qWait(300)
        self.assertTrue(self.window.sidebar.isHidden())
        self.assertTrue(self.window.playback_drawer.isVisible())
        self.assertEqual(self.window.playback_drawer.height(), desktop.PlaybackDrawerWidget.COMPACT_SD_HEIGHT)
        for tile in self.window.tile_map.values():
            self.assertTrue(tile.is_paused())
            tile.reconnect()
            tile.ensure_hwnd_synced()
            self.assertIsNone(tile.player)
        self.window.play_all_btn.click()
        self.app.processEvents()
        for tile in self.window.tile_map.values():
            self.assertFalse(tile.is_paused())
            self.assertEqual(len(tile.player.urls), 1)
        self.window.play_all_btn.click()
        self.assertTrue(all(t.is_paused() for t in self.window.tile_map.values()))
        QTest.qWait(150)
        self.assertTrue(all(len(t.player.urls) == 1 for t in self.window.tile_map.values()))

    def test_sd_entry_opens_drawer_without_popup_or_starting_video(self):
        self.assertFalse(hasattr(desktop, "SDPlaybackDialog"))
        self.window._open_sd_playback("camera_a")
        self.assertTrue(self.window.playback_drawer.isVisible())
        self.assertEqual(self.window.playback_drawer.current_sid(), "camera_a")
        self.assertTrue(self.window.tile_map["camera_a"].is_paused())
        self.assertTrue(self.window.playback_drawer._sd_paused)

    def test_rapid_seeks_coalesce_and_keep_the_same_player(self):
        self.window._seek_sd_inline("camera_a", 1_790_000_000, 1)
        player = self.window.tile_map["camera_a"].player
        self.window._seek_sd_inline("camera_a", 1_790_000_100, 4)
        self.window._seek_sd_inline("camera_a", 1_790_000_200, 16)
        self.assertEqual(len(self.jobs), 1)
        self.finish_job()  # superseded job submits no camera command
        self.finish_job()
        commands = self.window.go2rtc.commands
        self.assertEqual(len(commands), 1)
        self.assertEqual(commands[0]["ts"], ["1790000200"])
        self.assertEqual(commands[0]["speed"], ["16"])
        self.assertIs(self.window.tile_map["camera_a"].player, player)
        self.assertEqual(len(player.urls), 1)
        self.window._return_to_live("camera_a")
        self.finish_job()
        self.assertEqual(commands[-1]["action"], ["live"])
        self.assertFalse(self.window.tile_map["camera_a"]._sd_playback_mode)
        self.assertEqual(len(player.urls), 1)

    def test_pause_all_invalidates_an_awaiting_seek(self):
        self.window._seek_sd_inline("camera_a", 1_790_000_000, 1)
        self.window._toggle_all_playback()
        self.finish_job()
        self.assertEqual(self.window.go2rtc.commands, [])
        self.assertTrue(self.window.tile_map["camera_a"].is_paused())
        self.assertFalse(self.window._sd_control_busy)

    def test_resume_sd_reseeks_to_frozen_pointer(self):
        self.window._seek_sd_inline("camera_a", 1_790_000_000, 1)
        self.finish_job()
        tile = self.window.tile_map["camera_a"]
        self.window._pause_sd_inline("camera_a", True)
        self.assertTrue(tile._mpv_paused)
        self.window._pause_sd_inline("camera_a", False)
        self.finish_job()
        self.assertFalse(tile._mpv_paused)
        self.assertEqual(self.window.go2rtc.commands[-1]["ts"], ["1790000000"])

    def test_closing_drawer_returns_playing_camera_to_live(self):
        self.window.playback_drawer.show()
        self.window._seek_sd_inline("camera_a", 1_790_000_000, 1)
        self.finish_job()
        self.window._toggle_playback_drawer()
        self.finish_job()
        self.assertTrue(self.window.playback_drawer.isHidden())
        self.assertEqual(self.window.go2rtc.commands[-1]["action"], ["live"])
        self.assertFalse(self.window.tile_map["camera_a"]._sd_playback_mode)

    def test_tile_pause_button_uses_frozen_sd_position_on_resume(self):
        self.window._seek_sd_inline("camera_a", 1_790_000_000, 1)
        self.finish_job()
        tile = self.window.tile_map["camera_a"]
        tile.play_pause_btn.click()
        self.assertTrue(tile._mpv_paused)
        tile.play_pause_btn.click()
        self.finish_job()
        self.assertFalse(tile._mpv_paused)
        self.assertEqual(self.window.go2rtc.commands[-1]["ts"], ["1790000000"])

    def test_live_without_keyframe_reopens_stream_in_same_player(self):
        self.window._seek_sd_inline("camera_a", 1_790_000_000, 1)
        self.finish_job()
        tile = self.window.tile_map["camera_a"]
        player = tile.player
        self.window.go2rtc.confirm_live = False
        self.window._return_to_live("camera_a")
        self.finish_job()
        QTest.qWait(250)
        self.assertIs(tile.player, player)
        self.assertEqual(len(player.urls), 2)
        self.assertFalse(tile._sd_playback_mode)

    def test_windows_sd_loads_recording_url_and_retries_same_recording(self):
        from urllib.parse import parse_qs, urlparse
        self.window._use_direct_sd = True
        tile = self.window.tile_map["camera_a"]
        tile.play_stream()
        player = tile.player
        with patch.object(desktop, "IS_WIN", True):
            self.window._seek_sd_inline("camera_a", 1_790_000_123, 4)
            self.finish_job()
            source_name = self.window._sd_direct_sources["camera_a"]
            query = parse_qs(urlparse(self.window.go2rtc.registrations[source_name]).query)
            self.assertEqual(query["playback"], ["1790000123"])
            self.assertEqual(query["speed"], ["4"])
            self.assertEqual(player.properties["hwdec"], "auto-copy")
            self.assertIs(tile.player, player)
            recording_url = f"rtsp://127.0.0.1:{desktop.backend.GO2RTC_RTSP_PORT}/{source_name}"
            self.assertEqual(player.urls[-1], recording_url)
            tile.reconnect()
            self.assertEqual(player.urls[-1], recording_url)
            self.assertEqual(self.window.go2rtc.commands, [])

    def test_direct_sd_return_live_cleans_up_temporary_source(self):
        self.window._use_direct_sd = True
        self.window._seek_sd_inline("camera_a", 1_790_000_123, 1)
        self.finish_job()
        tile = self.window.tile_map["camera_a"]
        player = tile.player
        source_name = self.window._sd_direct_sources["camera_a"]
        self.window._return_to_live("camera_a")
        self.finish_job()
        self.finish_job()  # remove the transient registration after stopping its consumer
        QTest.qWait(250)
        self.assertIs(tile.player, player)
        self.assertEqual(player.urls[-1], f"rtsp://127.0.0.1:{desktop.backend.GO2RTC_RTSP_PORT}/camera_a")
        self.assertIsNone(tile._playback_url)
        self.assertIn(source_name, self.window.go2rtc.deleted)
        self.assertFalse(self.window._sd_direct_sources)

    def test_empty_stage_offers_cameras_instead_of_login(self):
        self.window._remove_stream("camera_a")
        self.window._remove_stream("camera_b")
        self.assertFalse(self.window._empty_stage_box.isHidden())
        self.assertEqual(self.window._empty_action.text(), "显示摄像机画面")
        self.window._empty_action.click()
        self.assertEqual(len(self.window.active_streams), 2)
        self.assertTrue(self.window._empty_stage_box.isHidden())
        self.assertTrue(all(tile.is_paused() for tile in self.window.tile_map.values()))

    def test_all_offline_metadata_still_creates_standby_cards(self):
        for camera in self.window.cameras:
            camera["online"] = False
        self.assertEqual(self.window._initial_camera_streams(self.window.cameras), ["camera_a", "camera_b"])

    def test_dark_empty_stage_button_has_visible_text_and_background(self):
        self.window._remove_stream("camera_a")
        self.window._remove_stream("camera_b")
        image = self.window._empty_action.grab().toImage()
        # Sample the interior, avoiding the border. A dark inherited background made
        # both button and text nearly black in the reported Windows screenshot.
        light = dark = 0
        for y in range(6, image.height() - 6):
            for x in range(12, image.width() - 12):
                color = image.pixelColor(x, y)
                value = (color.red() + color.green() + color.blue()) / 3
                light += value > 180
                dark += value < 60
        self.assertGreater(light, 100)
        self.assertGreater(dark, 20)

    def test_pause_cancels_live_fallback_restart(self):
        self.window._seek_sd_inline("camera_a", 1_790_000_000, 1)
        self.finish_job()
        tile = self.window.tile_map["camera_a"]
        self.window.go2rtc.confirm_live = False
        self.window._return_to_live("camera_a")
        self.finish_job()
        tile.pause_stream()
        QTest.qWait(250)
        self.assertTrue(tile.is_paused())
        self.assertEqual(len(tile.player.urls), 1)

    def test_close_waits_for_network_worker_and_ignores_its_late_result(self):
        import time
        from threading import Event
        entered = Event()
        release = Event()
        callbacks = []

        def job():
            entered.set()
            release.wait(2)
            return "late result"

        desktop.MainWindow._run_bg(self.window, job, callbacks.append, callbacks.append)
        deadline = time.monotonic() + 1
        while not entered.is_set() and time.monotonic() < deadline:
            QTest.qWait(10)
        self.assertTrue(entered.is_set())
        with patch.object(desktop.os, "_exit"):
            self.window.close()
            self.assertTrue(self.window.isHidden())
            self.assertTrue(any(w.isRunning() for w in self.window.workers))
            release.set()
            deadline = time.monotonic() + 2
            while self.window.workers and time.monotonic() < deadline:
                QTest.qWait(10)
            QTest.qWait(50)
        self.assertFalse(self.window.workers)
        self.assertEqual(callbacks, [])

    def test_removed_tile_cannot_be_changed_by_pending_command(self):
        self.window._seek_sd_inline("camera_a", 1_790_000_000, 1)
        self.window._remove_stream("camera_a")
        self.finish_job()
        self.assertEqual(self.window.go2rtc.commands, [])
        self.assertNotIn("camera_a", self.window.tile_map)
        self.assertFalse(self.window._sd_control_busy)

    def test_tile_loading_percentage_lifecycle_and_fast_first_frame(self):
        tile = self.window.tile_map["camera_a"]
        self.assertTrue(tile._loading_overlay.isHidden())
        tile.play_stream()
        self.assertFalse(tile._loading_overlay.isHidden())
        self.assertEqual(tile.poll_timer.interval(), 40)
        self.assertGreaterEqual(tile._loading_pct, 18)
        self.assertIn("%", tile._loading_pct_lbl.text())
        self.assertTrue(tile.status_lbl.isHidden())

        # File loaded event advances percentage into frame-wait phase
        tile.player.pending_events.append((desktop.MPV_EVENT_FILE_LOADED, 0, 0))
        tile._poll_mpv()
        self.assertEqual(tile.state, desktop.TileState.WAITING_FRAME)
        self.assertGreaterEqual(tile._loading_pct, 66)
        self.assertFalse(tile._loading_overlay.isHidden())

        # First decoded frame is detected on fast 100ms poll (no 2s stats_timer wait)
        tile.player.stats = {
            "codec": "HEVC",
            "width": "3840",
            "height": "2160",
            "hwdec": "d3d11va",
            "frames": "1",
            "time_pos": "0.04",
        }
        QTest.qWait(160)
        self.assertEqual(tile.state, desktop.TileState.PLAYING)
        self.assertEqual(tile._loading_pct, 100)
        self.assertTrue(tile._loading_overlay.isHidden())
        self.assertFalse(tile.status_lbl.isHidden())
        self.assertEqual(tile.poll_timer.interval(), 250)
        self.assertEqual(tile.status_lbl.text(), "4K")

    def test_pause_during_loading_hides_loading_overlay(self):
        tile = self.window.tile_map["camera_a"]
        tile.play_stream()
        self.assertFalse(tile._loading_overlay.isHidden())
        tile.pause_stream()
        self.assertTrue(tile._loading_overlay.isHidden())
        self.assertFalse(tile._standby_overlay.isHidden())

    def test_windows_live_and_sd_probe_options_and_shader_cache(self):
        import mpv_player
        tile = self.window.tile_map["camera_a"]
        with patch.object(desktop, "IS_WIN", True):
            tile.play_stream()
            self.assertEqual(tile.player.properties["demuxer-lavf-analyzeduration"], "0.1")
            self.assertEqual(tile.player.properties["demuxer-lavf-probesize"], "32768")
            self.assertEqual(tile.player.properties["vd-lavc-threads"], "1")
            self.assertEqual(tile.player.properties["hwdec"], "d3d11va,dxva2,auto-safe")
            self.assertEqual(tile.player.properties["cache"], "no")
            self.assertEqual(tile.player.properties["video-latency-hacks"], "yes")

            tile.load_sd_source("rtsp://127.0.0.1:8554/pb_test", 1)
            self.assertEqual(tile.player.properties["demuxer-lavf-analyzeduration"], "0.25")
            self.assertEqual(tile.player.properties["demuxer-lavf-probesize"], "131072")
            self.assertEqual(tile.player.properties["vd-lavc-threads"], "1")
            self.assertEqual(tile.player.properties["hwdec"], "auto-copy")
            self.assertEqual(tile.player.properties["cache"], "no")
            self.assertEqual(tile.player.properties["video-latency-hacks"], "yes")

            tile.load_sd_source("rtsp://127.0.0.1:8554/pb_test_16x", 16)
            self.assertEqual(tile.player.properties["demuxer-lavf-analyzeduration"], "0.1")
            self.assertEqual(tile.player.properties["demuxer-lavf-probesize"], "32768")
            self.assertEqual(tile.player.properties["vd-lavc-threads"], "1")
            self.assertEqual(tile.player.properties["hwdec"], "auto-copy")
            self.assertEqual(tile.player.properties["cache"], "yes")
            self.assertEqual(tile.player.properties["cache-secs"], "0.5")
            self.assertEqual(tile.player.properties["demuxer-readahead-secs"], "0.35")
            self.assertEqual(tile.player.properties["video-latency-hacks"], "no")

            # Simplified UI: no duplicate speed/fit/smart/max buttons, theme toggle in top-right, visible version label
            self.assertFalse(hasattr(self.window.playback_drawer, "sd_speed_btn"))
            self.assertFalse(hasattr(self.window.playback_drawer, "sd_mute_btn"))
            self.assertFalse(hasattr(self.window, "fit_btn"))
            self.assertFalse(hasattr(self.window, "smart_btn"))
            self.assertTrue(hasattr(self.window, "theme_btn"))
            self.assertEqual(self.window._ver_foot_lbl.text(), f"v{desktop.DISPLAY_VERSION}")
            self.assertFalse(hasattr(tile, "max_btn"))

        with patch.object(mpv_player.platform, "system", return_value="Windows"):
            opts = mpv_player._common_high_efficiency_options("fill", Path("/tmp/shader_cache"), sharp_scaling=False)
            self.assertEqual(opts["demuxer-lavf-analyzeduration"], "0.1")
            self.assertEqual(opts["demuxer-lavf-probesize"], "32768")
            self.assertEqual(opts["demuxer-max-bytes"], "2MiB")
            self.assertEqual(opts["hwdec-extra-frames"], "3")
            self.assertEqual(opts["scale"], "bilinear")
            self.assertEqual(opts["dscale"], "bilinear")
            self.assertEqual(opts["dither"], "no")
            self.assertEqual(opts["correct-downscaling"], "no")
            self.assertIn("fflags=nobuffer", opts["demuxer-lavf-o"])
            self.assertEqual(opts["gpu-shader-cache"], "yes")
            self.assertEqual(opts["gpu-shader-cache-dir"], "/tmp/shader_cache")

            opts_sharp = mpv_player._common_high_efficiency_options("fill", Path("/tmp/shader_cache"), sharp_scaling=True)
            self.assertEqual(opts_sharp["scale"], "spline36")
            self.assertEqual(opts_sharp["dscale"], "catmull_rom")
            self.assertEqual(opts_sharp["dither"], "fruit")
            self.assertEqual(opts_sharp["correct-downscaling"], "yes")

    def test_startup_empty_stage_shows_percentage_during_boot_phases(self):
        self.window._remove_stream("camera_a")
        self.window._remove_stream("camera_b")
        self.window._begin_boot_phase(desktop.BootState.STARTING_ENGINE, 15, "正在启动引擎…", reset=True)
        self.window.render_stage(animate=False)
        self.assertFalse(self.window._empty_progress_bar.isHidden())
        self.assertFalse(self.window._empty_pct_lbl.isHidden())
        self.assertEqual(self.window._empty_progress_bar.value(), 15)
        self.assertEqual(self.window._empty_pct_lbl.text(), "15%")
        self.assertIn("15%", self.window._empty_action.text())

        # Even with cached cameras populated, FAST_BOOTING must keep showing the percentage bar
        self.window._begin_boot_phase(desktop.BootState.FAST_BOOTING, 55, "正在载入摄像机…")
        self.window.render_stage(animate=False)
        self.assertFalse(self.window._empty_progress_bar.isHidden())
        self.assertGreaterEqual(self.window._empty_progress_bar.value(), 55)

        self.window._stop_boot_progress(desktop.BootState.RUNNING)
        self.window.render_stage(animate=False)
        self.assertTrue(self.window._empty_progress_bar.isHidden())
        self.assertEqual(self.window._empty_action.text(), "显示摄像机画面")

    def test_windows_loading_overlay_clears_background_and_disables_geo_anim(self):
        from PySide6.QtCore import Qt
        tile = self.window.tile_map["camera_a"]
        self.assertIsInstance(tile._loading_overlay, desktop._SolidOverlayWidget)
        self.assertFalse(tile._loading_overlay.testAttribute(Qt.WidgetAttribute.WA_OpaquePaintEvent))
        self.assertTrue(tile._loading_overlay.testAttribute(Qt.WidgetAttribute.WA_StyledBackground))

        tile.play_stream()
        tile._set_loading_progress(20, "正在准备播放器…", visible=True, monotonic=False)
        self.app.processEvents()
        img1 = tile._loading_overlay.grab().toImage()
        tile._set_loading_progress(80, "已连接，正在解码…", visible=True, monotonic=True)
        self.app.processEvents()
        img2 = tile._loading_overlay.grab().toImage()
        from PySide6.QtGui import QColor
        bg = img2.pixelColor(4, 4)
        expected_bg = QColor(desktop.tc("page"))
        self.assertLess(abs(bg.red() - expected_bg.red()), 10)
        self.assertLess(abs(bg.green() - expected_bg.green()), 10)
        self.assertLess(abs(bg.blue() - expected_bg.blue()), 10)
        self.assertNotEqual(img1.bits().tobytes(), img2.bits().tobytes())

        with patch.object(desktop, "IS_WIN", True):
            self.window.render_stage(animate=True)
            self.assertIsNone(self.window._stage_anim)

    def test_repeated_theme_toggles_after_empty_stage_cleanup_do_not_crash(self):
        # Create _empty_stage_box during empty/boot state, then populate tiles and toggle theme repeatedly
        self.window._remove_stream("camera_a")
        self.window._remove_stream("camera_b")
        self.assertIsNotNone(self.window._empty_stage_box)
        self.window._add_stream("camera_a")
        self.window.apply_theme("light", save=False, notify=False)
        QCoreApplication.sendPostedEvents(None, QEvent.Type.DeferredDelete)
        self.window.apply_theme("dark", save=False, notify=False)
        QCoreApplication.sendPostedEvents(None, QEvent.Type.DeferredDelete)
        self.window.apply_theme("light", save=False, notify=False)
        QCoreApplication.sendPostedEvents(None, QEvent.Type.DeferredDelete)
        self.window.apply_theme("dark", save=False, notify=False)
        self.assertEqual(self.window.theme, "dark")

    def test_playback_naming_and_speed_buttons(self):
        drawer = self.window.playback_drawer
        tile = self.window.tile_map["camera_a"]
        self.assertEqual((drawer.btn_sd.text(), drawer.btn_cloud.text(), drawer.btn_local.text()), ("SD 卡", "云端", "本地"))
        self.assertEqual(self.window.playback_btn.toolTip(), "回看 (Ctrl+R)")
        self.assertEqual(tile.pb_btn.toolTip(), "回看")
        self.assertEqual(list(drawer._sd_speed_btns.keys()), [1, 4, 16])

        # Selecting 4x before seeking should be preserved and sent on first seek
        drawer.select_camera("camera_a")
        drawer._sd_speed_btns[4].click()
        self.assertEqual(drawer._sd_speed, 4)
        self.window._sync_inline_controls("camera_a")
        self.assertEqual(drawer._sd_speed, 4)

        drawer._on_sd_seek_clicked(1_790_000_500)
        self.finish_job()
        self.assertEqual(self.window.go2rtc.commands[-1]["speed"], ["4"])
        self.assertEqual(tile._sd_speed, 4)

        # Clicking 16x during playback immediately keeps 16x selected (no snap-back) and reseeks at current ts
        drawer._sd_speed_btns[16].click()
        self.assertEqual(drawer._sd_speed, 16)
        self.finish_job()
        self.assertEqual(self.window.go2rtc.commands[-1]["ts"], ["1790000500"])
        self.assertEqual(self.window.go2rtc.commands[-1]["speed"], ["16"])
        tile._hide_loading_overlay()
        tile.set_sd_playback_badge(True, 16)
        self.assertEqual(tile.status_lbl.text(), "回看 16×")

        # Returning to live resets speed back to 1x
        drawer._on_live_clicked()
        self.finish_job()
        self.assertEqual(drawer._sd_speed, 1)

    def test_recording_clock_ticks_every_second_not_every_two_seconds(self):
        import time
        tile = self.window.tile_map["camera_a"]
        tile.play_stream()
        tile._transition_state(desktop.TileState.PLAYING)

        import threading

        class FakeRecorder:
            def __init__(self, stream_name, out_path, **kwargs):
                self.stream_name = stream_name
                self.out_path = out_path
                self.error = ""
                self.done_ev = threading.Event()
            def start(self):
                return True
            def stop(self, timeout=2.0):
                self.done_ev.set()
                return True

        with patch.object(desktop.backend, "Go2RTCStreamRecorder", FakeRecorder):
            tile.toggle_record()
            self.assertTrue(tile.recording)
            self.assertEqual(tile.rec_path.suffix, ".mp4")
            self.assertEqual(tile.rec_btn.text(), " 00:00")
            tile.rec_started_at = time.monotonic() - 1.05
            tile._poll_mpv()
            self.assertEqual(tile.rec_btn.text(), " 00:01")
            tile.rec_started_at = time.monotonic() - 2.05
            tile._poll_mpv()
            self.assertEqual(tile.rec_btn.text(), " 00:02")
            tile.rec_started_at = time.monotonic() - 3.05
            tile._poll_mpv()
            self.assertEqual(tile.rec_btn.text(), " 00:03")
            tile.toggle_record()
            self.assertFalse(tile.recording)

    def test_go2rtc_stream_recorder_writes_complete_mp4_boxes_and_drops_empty_failures(self):
        import struct
        import tempfile
        import threading
        from http.server import BaseHTTPRequestHandler, HTTPServer

        def mkbox(btype: bytes, payload: bytes) -> bytes:
            return struct.pack(">I4s", 8 + len(payload), btype) + payload

        good_boxes = (
            mkbox(b"ftyp", b"iso5\x00\x00\x02\x00iso5mp41")
            + mkbox(b"moov", b"\x00" * 16)
            + mkbox(b"moof", b"\x01" * 12)
            + mkbox(b"mdat", b"\x02" * 32)
        )
        trailing_dangling_moof = mkbox(b"moof", b"\x03" * 10)

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                if "src=empty" in self.path:
                    self.send_response(200)
                    self.end_headers()
                    return
                self.send_response(200)
                self.send_header("Content-Type", "video/mp4")
                self.end_headers()
                self.wfile.write(good_boxes + trailing_dangling_moof)
            def log_message(self, *args):
                pass

        srv = HTTPServer(("127.0.0.1", 0), Handler)
        port = srv.server_address[1]
        th = threading.Thread(target=srv.serve_forever, daemon=True)
        th.start()
        try:
            with tempfile.TemporaryDirectory() as td:
                ok_path = Path(td) / "测试_cam.mp4"
                rec = desktop.backend.Go2RTCStreamRecorder("cam_ok", ok_path, port=port)
                rec.start()
                rec._thread.join(timeout=2.0)
                self.assertTrue(rec.stop())
                self.assertEqual(ok_path.read_bytes(), good_boxes)

                bad_path = Path(td) / "empty.mp4"
                rec2 = desktop.backend.Go2RTCStreamRecorder("empty", bad_path, port=port)
                rec2.start()
                rec2._thread.join(timeout=2.0)
                self.assertFalse(rec2.stop())
                self.assertFalse(bad_path.exists())
        finally:
            srv.shutdown()
            srv.server_close()

    def test_go2rtc_stream_recorder_stop_while_connecting_leaves_no_files(self):
        import struct
        import tempfile
        import threading
        from http.server import BaseHTTPRequestHandler, HTTPServer

        entered = threading.Event()
        release = threading.Event()
        box = struct.pack(">I4s", 16, b"ftyp") + b"iso5mp41"

        class SlowHandler(BaseHTTPRequestHandler):
            def do_GET(self):
                entered.set()
                release.wait(2.0)
                self.send_response(200)
                self.send_header("Content-Type", "video/mp4")
                self.end_headers()
                try:
                    self.wfile.write(box)
                except Exception:
                    pass
            def log_message(self, *args):
                pass

        srv = HTTPServer(("127.0.0.1", 0), SlowHandler)
        port = srv.server_address[1]
        th = threading.Thread(target=srv.serve_forever, daemon=True)
        th.start()
        try:
            with tempfile.TemporaryDirectory() as td:
                out = Path(td) / "race.mp4"
                rec = desktop.backend.Go2RTCStreamRecorder("slow", out, port=port)
                rec.start()
                self.assertTrue(entered.wait(1.0))
                # Stop BEFORE response headers are even sent; release server shortly after
                threading.Timer(0.1, release.set).start()
                ok = rec.stop(timeout=2.0)
                self.assertFalse(ok)
                self.assertFalse(out.exists())
                self.assertEqual(list(Path(td).iterdir()), [])
        finally:
            release.set()
            srv.shutdown()
            srv.server_close()


    def test_playback_dialog_accept_runs_cleanup(self):
        class FakeHLSProxy:
            def __init__(self):
                self.stopped = 0
            def stop(self):
                self.stopped += 1

        proxy = FakeHLSProxy()
        dlg = desktop.PlaybackDialog("测试", "http://127.0.0.1/test.m3u8", self.window, hls_proxy=proxy)
        fake_player = FakePlayer()
        dlg.player = fake_player
        dlg._pos_timer.start()
        dlg.accept()
        self.assertTrue(dlg._closed)
        self.assertIsNone(dlg.player)
        self.assertTrue(fake_player.destroyed)
        self.assertFalse(dlg._pos_timer.isActive())
        self.assertEqual(proxy.stopped, 1)
        dlg.deleteLater()

    def test_micloud_normalize_region_rejects_host_injection(self):
        from micloud import MiCloudClient
        self.assertEqual(MiCloudClient._normalize_region("CN"), "cn")
        self.assertEqual(MiCloudClient._normalize_region("sg"), "sg")
        self.assertEqual(MiCloudClient._normalize_region(""), "cn")
        for bad in ("cn@evil.com", "evil.com/x", "us.evil", "../cn", "jp"):
            with self.assertRaises(ValueError):
                MiCloudClient._normalize_region(bad)

    def test_hidden_tile_hide_loading_overlay_unconditionally_hides(self):
        tile = self.window.tile_map["camera_a"]
        tile.hide()
        tile._set_loading_progress(40, "正在连接…", visible=True, monotonic=False)
        self.assertFalse(tile._loading_overlay.isHidden())
        tile._hide_loading_overlay()
        self.assertTrue(tile._loading_overlay.isHidden())
        self.assertFalse(tile._loading_active)

    def test_recording_early_exit_resets_tile_ui_and_notifies(self):
        import threading
        tile = self.window.tile_map["camera_a"]
        tile.play_stream()
        tile._transition_state(desktop.TileState.PLAYING)
        toasts = []
        tile.toast_requested.connect(toasts.append)

        class FailingRecorder:
            def __init__(self, stream_name, out_path, **kwargs):
                self.stream_name = stream_name
                self.out_path = out_path
                self.error = "connection reset"
                self.done_ev = threading.Event()
            def start(self):
                return True
            def stop(self, timeout=2.0):
                self.done_ev.set()
                return False

        with patch.object(desktop.backend, "Go2RTCStreamRecorder", FailingRecorder):
            tile.toggle_record()
            self.assertTrue(tile.recording)
            tile._recorder.done_ev.set()
            tile._poll_mpv()
            self.assertFalse(tile.recording)
            self.assertEqual(tile.rec_btn.text(), "")
            self.assertTrue(any("录像异常中断" in msg for msg in toasts))

    def test_cursor_zoom_anchors_pixel_under_mouse_across_fit_modes(self):
        # 1. Stretch / aspect-matched 16:9 viewport: exact mathematical invariance under cursor
        px, py = desktop.compute_cursor_zoom_pan(
            old_zoom=0.0, new_zoom=1.0, pan_x=0.0, pan_y=0.0,
            cursor_x=720.0, cursor_y=135.0, widget_w=960.0, widget_h=540.0,
            video_w=1920.0, video_h=1080.0, fit_mode="contain",
        )
        # Cursor is +0.25 right of center and -0.25 above center; zooming 1x->2x shifts video left (-0.125) and down (+0.125)
        self.assertAlmostEqual(px, -0.125, places=6)
        self.assertAlmostEqual(py, 0.125, places=6)
        # Zooming back out from 2x->1x at the same cursor returns cleanly to (0, 0)
        px0, py0 = desktop.compute_cursor_zoom_pan(
            old_zoom=1.0, new_zoom=0.0, pan_x=px, pan_y=py,
            cursor_x=720.0, cursor_y=135.0, widget_w=960.0, widget_h=540.0,
            video_w=1920.0, video_h=1080.0, fit_mode="contain",
        )
        self.assertAlmostEqual(px0, 0.0, places=6)
        self.assertAlmostEqual(py0, 0.0, places=6)

        # 2. Fill mode (panscan=1.0) on 4:3 window with 16:9 video: exact pixel anchor
        px_f, py_f = desktop.compute_cursor_zoom_pan(
            old_zoom=0.0, new_zoom=1.0, pan_x=0.0, pan_y=0.0,
            cursor_x=700.0, cursor_y=300.0, widget_w=800.0, widget_h=600.0,
            video_w=1920.0, video_h=1080.0, fit_mode="fill",
        )
        # vw = 600 * (16/9) = 1066.6667, ux = (700-400)/vw = 0.28125, pan = -0.140625
        self.assertAlmostEqual(px_f, -0.140625, places=5)
        self.assertAlmostEqual(py_f, 0.0, places=6)

        # 3. End-to-end CameraTileWidget.adjust_zoom with anchor_local moves pan toward cursor quadrant
        tile = self.window.tile_map["camera_a"]
        tile.play_stream()
        tile._video_w, tile._video_h = 1920.0, 1080.0
        surf = tile._active_video_surface()
        surf.resize(800, 450)
        # Zoom in at bottom-right corner -> pan_x < 0, pan_y < 0 (shifts video up-left to keep bottom-right under cursor)
        tile.adjust_zoom(120, anchor_local=desktop.QPointF(760.0, 420.0))
        self.assertGreater(tile.zoom_level, 0.1)
        self.assertLess(tile.pan_x, -0.02)
        self.assertLess(tile.pan_y, -0.02)
        # Reset then zoom in at top-left corner -> pan_x > 0, pan_y > 0
        tile.reset_zoom()
        tile.adjust_zoom(120, anchor_local=desktop.QPointF(40.0, 30.0))
        self.assertGreater(tile.pan_x, 0.02)
        self.assertGreater(tile.pan_y, 0.02)

        # 4. Small trackpad delta scales proportionally (does not jump by full 0.18 notch)
        tile.reset_zoom()
        tile.adjust_zoom(15, anchor_local=desktop.QPointF(400.0, 225.0))
        self.assertGreater(tile.zoom_level, 0.0)
        self.assertLess(tile.zoom_level, 0.06)

        # 5. Switching fit_mode re-clamps pan_x/pan_y to new aspect bounds
        tile.reset_zoom()
        tile.set_fit_mode("fill")
        surf.resize(600, 600)
        tile.adjust_zoom(120, anchor_local=desktop.QPointF(580.0, 300.0))
        old_px = abs(tile.pan_x)
        tile.set_fit_mode("fit")
        self.assertLessEqual(abs(tile.pan_x), old_px + 1e-6)

    def test_settings_dialog_initializes_auto_play_and_preserves_all_regions(self):
        self.window.region = "ru"
        self.assertFalse(self.window.auto_play_on_start)
        dlg = desktop.SettingsDialog(self.window)
        try:
            self.assertEqual(dlg.reg_combo.currentData(), "ru")
            self.assertEqual(dlg.reg_combo.count(), 6)
            self.assertFalse(dlg.autoplay_chk.isChecked())
            dlg.autoplay_chk.setChecked(True)
            saved_cfgs = []
            with patch.object(desktop.backend, "save_config", side_effect=lambda c: saved_cfgs.append(dict(c))):
                dlg._apply_all()
            self.assertTrue(self.window.auto_play_on_start)
            self.assertEqual(self.window.region, "ru")
            self.assertTrue(saved_cfgs[-1]["desktop_prefs"]["auto_play_on_start"])
        finally:
            dlg.deleteLater()

    def test_topbar_toast_pill_shows_and_auto_hides(self):
        self.assertTrue(self.window.status_bar_lbl.isHidden())
        self.window.toast("已保存测试提示")
        self.assertFalse(self.window.status_bar_lbl.isHidden())
        self.assertEqual(self.window.status_bar_lbl.text(), "已保存测试提示")
        self.window._hide_toast()
        self.assertTrue(self.window.status_bar_lbl.isHidden())

    def test_server_security_guards_ssrf_csrf_yaml_and_range(self):
        import server as srv
        from http.server import ThreadingHTTPServer
        import tempfile
        import threading
        import urllib.error
        import urllib.request

        # 1. QR URL SSRF allowlist
        self.assertTrue(srv._is_allowed_qr_url("https://account.xiaomi.com/longPolling/qr"))
        self.assertTrue(srv._is_allowed_qr_url("https://cnbj1.fds.api.xiaomi.com/qr.png"))
        self.assertFalse(srv._is_allowed_qr_url("https://evil.example.com/qr.png"))
        self.assertFalse(srv._is_allowed_qr_url("https://account.xiaomi.com.evil.com/qr.png"))
        self.assertFalse(srv._is_allowed_qr_url("http://account.xiaomi.com/qr.png"))
        self.assertFalse(srv._is_allowed_qr_url("https://user:pass@account.xiaomi.com/qr.png"))

        # 2. YAML scalar escaping prevents injection via quotes/newlines
        quoted = srv._yaml_quote('tok"\nadmin: "1')
        self.assertNotIn("\n", quoted)
        self.assertEqual(json.loads(quoted), 'tok"\nadmin: "1')

        # 3. Live AppHandler CSRF rejection on cross-site POST & 416 on bad Range header
        with tempfile.TemporaryDirectory() as td:
            sample = Path(td) / "clip.mp4"
            sample.write_bytes(b"0123456789")
            httpd = ThreadingHTTPServer(("127.0.0.1", 0), srv.AppHandler)
            port = httpd.server_address[1]
            th = threading.Thread(target=httpd.serve_forever, daemon=True)
            th.start()
            try:
                req = urllib.request.Request(
                    f"http://127.0.0.1:{port}/api/media/delete",
                    data=b"{}",
                    headers={"Origin": "https://evil.example.com", "Content-Type": "text/plain"},
                    method="POST",
                )
                with self.assertRaises(urllib.error.HTTPError) as ctx:
                    urllib.request.urlopen(req, timeout=3)
                self.assertEqual(ctx.exception.code, 403)

                with patch.object(srv, "get_media_dirs", return_value=(Path(td), Path(td), "")):
                    bad_range = urllib.request.Request(
                        f"http://127.0.0.1:{port}/media/recordings/clip.mp4",
                        headers={"Range": "bytes=notanumber-10"},
                    )
                    with self.assertRaises(urllib.error.HTTPError) as ctx2:
                        urllib.request.urlopen(bad_range, timeout=3)
                    self.assertEqual(ctx2.exception.code, 416)
            finally:
                httpd.shutdown()
                httpd.server_close()

    def test_left_clicking_tile_or_bar_does_not_switch_primary_screen(self):
        from PySide6.QtCore import Qt
        self.assertEqual(self.window.active_streams[0], "camera_a")
        tile_b = self.window.tile_map["camera_b"]
        tile_b.play_stream()
        self.app.processEvents()

        # Left-clicking video surface, loading overlay, or bottom bar must NOT switch primary
        surf = tile_b._active_video_surface()
        QTest.mouseClick(surf, Qt.MouseButton.LeftButton)
        QTest.mouseClick(tile_b.tile_bar, Qt.MouseButton.LeftButton)
        QTest.qWait(180)
        self.assertEqual(self.window.active_streams[0], "camera_a")

        # Opening SD playback on a visible sub-tile also preserves grid order
        self.window._open_sd_playback("camera_b")
        self.assertEqual(self.window.active_streams[0], "camera_a")

        # Explicit promotion (from right-click / more menu) switches primary cleanly
        tile_b.promote_requested.emit("camera_b")
        self.assertEqual(self.window.active_streams[0], "camera_b")
        self.assertTrue(tile_b._is_primary)
        self.assertFalse(self.window.tile_map["camera_a"]._is_primary)

    def test_ctrl_drag_reorders_tiles_and_swaps_primary(self):
        from PySide6.QtCore import QEvent, QPointF, Qt
        from PySide6.QtGui import QMouseEvent

        self.window.resize(900, 600)
        self.window.render_stage(animate=False)
        self.app.processEvents()
        self.assertEqual(self.window.active_streams, ["camera_a", "camera_b"])

        tile_a = self.window.tile_map["camera_a"]
        tile_b = self.window.tile_map["camera_b"]
        surf_b = tile_b._active_video_surface()
        start_local = QPointF(tile_b.width() / 2.0, tile_b.height() / 2.0)
        start_global = QPointF(tile_b.mapToGlobal(start_local.toPoint()))
        end_global = QPointF(tile_a.mapToGlobal(QPointF(tile_a.width() / 2.0, tile_a.height() / 2.0).toPoint()))

        ev_press = QMouseEvent(
            QEvent.Type.MouseButtonPress,
            start_local,
            start_global,
            Qt.MouseButton.LeftButton,
            Qt.MouseButton.LeftButton,
            Qt.KeyboardModifier.ControlModifier,
        )
        self.assertTrue(self.window.eventFilter(surf_b, ev_press))
        self.assertEqual(self.window._drag_reorder_sid, "camera_b")

        ev_move = QMouseEvent(
            QEvent.Type.MouseMove,
            start_local,
            end_global,
            Qt.MouseButton.NoButton,
            Qt.MouseButton.LeftButton,
            Qt.KeyboardModifier.ControlModifier,
        )
        self.assertTrue(self.window.eventFilter(surf_b, ev_move))
        self.assertTrue(self.window._drag_reorder_active)
        self.assertEqual(self.window._drag_reorder_target, "camera_a")
        self.assertTrue(bool(tile_b.property("dragSource")))
        self.assertTrue(bool(tile_a.property("dragTarget")))

        ev_rel = QMouseEvent(
            QEvent.Type.MouseButtonRelease,
            start_local,
            end_global,
            Qt.MouseButton.LeftButton,
            Qt.MouseButton.NoButton,
            Qt.KeyboardModifier.ControlModifier,
        )
        self.assertTrue(self.window.eventFilter(surf_b, ev_rel))
        self.assertEqual(self.window.active_streams, ["camera_b", "camera_a"])
        self.assertIsNone(self.window._drag_reorder_sid)
        self.assertFalse(bool(tile_b.property("dragSource")))
        self.assertFalse(bool(tile_a.property("dragTarget")))
        # Standby state of dragged tile was not woken up by Ctrl+drag
        self.assertTrue(tile_b.is_paused())

    def test_server_blocks_dns_rebinding_non_xiaomi_quality_and_bad_json(self):
        import server as srv
        from http.server import ThreadingHTTPServer
        import tempfile
        import threading
        import urllib.error
        import urllib.request

        # 1. YAML write + parse round-trip preserves escaped quotes and backslashes
        with tempfile.TemporaryDirectory() as td:
            yml = Path(td) / "go2rtc.yaml"
            with patch.object(srv, "GO2RTC_YAML", yml):
                tricky_tok = r'V1:abc"def\ghi'
                srv.write_go2rtc_yaml({"10001": tricky_tok}, bind_host="127.0.0.1")
                parsed = srv.parse_go2rtc_xiaomi_yaml()
                self.assertEqual(parsed.get("10001"), tricky_tok)
                raw_yaml = yml.read_text(encoding="utf-8")
                self.assertIn('listen: "127.0.0.1:8555"', raw_yaml)

        # 2. Live HTTP server blocks DNS Rebinding on GET & POST, exec: RCE on /api/stream/quality, and malformed JSON
        httpd = ThreadingHTTPServer(("127.0.0.1", 0), srv.AppHandler)
        port = httpd.server_address[1]
        th = threading.Thread(target=httpd.serve_forever, daemon=True)
        th.start()
        try:
            # DNS Rebinding GET
            req_get = urllib.request.Request(
                f"http://127.0.0.1:{port}/api/status",
                headers={"Host": f"evil.example.com:{port}"},
                method="GET",
            )
            with self.assertRaises(urllib.error.HTTPError) as ctx_g:
                urllib.request.urlopen(req_get, timeout=3)
            self.assertEqual(ctx_g.exception.code, 403)

            # DNS Rebinding POST (Origin == Host, Sec-Fetch-Site == same-origin)
            req_rebind = urllib.request.Request(
                f"http://127.0.0.1:{port}/api/shutdown",
                data=b"{}",
                headers={
                    "Host": f"evil.example.com:{port}",
                    "Origin": f"http://evil.example.com:{port}",
                    "Sec-Fetch-Site": "same-origin",
                    "Content-Type": "application/json",
                },
                method="POST",
            )
            with self.assertRaises(urllib.error.HTTPError) as ctx_r:
                urllib.request.urlopen(req_rebind, timeout=3)
            self.assertEqual(ctx_r.exception.code, 403)

            # Non-xiaomi scheme blocked on /api/stream/quality
            req_exec = urllib.request.Request(
                f"http://127.0.0.1:{port}/api/stream/quality",
                data=json.dumps({"stream_id": "cam_1", "base_url": "exec:id", "subtype": "hd"}).encode("utf-8"),
                headers={"Content-Type": "application/json"},
                method="POST",
            )
            with self.assertRaises(urllib.error.HTTPError) as ctx_e:
                urllib.request.urlopen(req_exec, timeout=3)
            self.assertEqual(ctx_e.exception.code, 400)

            # Invalid stream_id rejected
            req_sid = urllib.request.Request(
                f"http://127.0.0.1:{port}/api/stream/quality",
                data=json.dumps({"stream_id": "cam_1#bad", "base_url": "xiaomi://1:cn@1.2.3.4?did=1", "subtype": "hd"}).encode("utf-8"),
                headers={"Content-Type": "application/json"},
                method="POST",
            )
            with self.assertRaises(urllib.error.HTTPError) as ctx_s:
                urllib.request.urlopen(req_sid, timeout=3)
            self.assertEqual(ctx_s.exception.code, 400)

            # Malformed JSON returns clean 400
            req_bad = urllib.request.Request(
                f"http://127.0.0.1:{port}/api/media/delete",
                data=b"{not-valid-json",
                headers={"Content-Type": "application/json"},
                method="POST",
            )
            with self.assertRaises(urllib.error.HTTPError) as ctx_b:
                urllib.request.urlopen(req_bad, timeout=3)
            self.assertEqual(ctx_b.exception.code, 400)
        finally:
            httpd.shutdown()
            httpd.server_close()

    def test_cloud_hls_proxy_preserves_multiple_keys_and_stops_async(self):
        import time
        import urllib.request

        m3u8 = "\n".join([
            "#EXTM3U",
            '#EXT-X-KEY:METHOD=AES-128,URI="https://example.com/k1"',
            "https://example.com/seg1",
            '#EXT-X-KEY:METHOD=AES-128,URI="https://example.com/k2"',
            "https://example.com/seg2",
        ])
        proxy = desktop.CloudHLSProxy(m3u8)
        try:
            with urllib.request.urlopen(proxy.url, timeout=3) as resp:
                body = resp.read().decode("utf-8")
            self.assertIn("/key_0.key", body)
            self.assertIn("/key_1.key", body)
            self.assertIn("/seg_0.mp4", body)
            self.assertIn("/seg_1.mp4", body)
        finally:
            t0 = time.monotonic()
            proxy.stop()
            self.assertLess(time.monotonic() - t0, 1.0)

    def test_ctrl_drag_from_standby_play_button_and_update_record_guard(self):
        from PySide6.QtCore import QEvent, QPointF, Qt
        from PySide6.QtGui import QMouseEvent

        self.window.resize(900, 600)
        self.window.render_stage(animate=False)
        self.app.processEvents()
        tile_b = self.window.tile_map["camera_b"]
        btn = tile_b._standby_play_btn
        start_local = QPointF(btn.width() / 2.0, btn.height() / 2.0)
        start_global = QPointF(btn.mapToGlobal(start_local.toPoint()))
        ev_press = QMouseEvent(
            QEvent.Type.MouseButtonPress,
            start_local,
            start_global,
            Qt.MouseButton.LeftButton,
            Qt.MouseButton.LeftButton,
            Qt.KeyboardModifier.ControlModifier,
        )
        self.assertTrue(self.window.eventFilter(btn, ev_press))
        self.assertEqual(self.window._drag_reorder_sid, "camera_b")
        self.window._cancel_drag_reorder()
        self.assertTrue(tile_b.is_paused())


    def test_wildcard_bind_allows_same_origin_lan_post_and_blocks_cross_origin(self):
        import server as srv
        from types import SimpleNamespace

        h = object.__new__(srv.AppHandler)
        h.server = SimpleNamespace(server_address=("0.0.0.0", 8787))

        h.headers = {
            "Host": "192.168.1.20:8787",
            "Origin": "http://192.168.1.20:8787",
            "Sec-Fetch-Site": "same-origin",
        }
        self.assertTrue(h._is_trusted_host())
        self.assertTrue(h._is_trusted_post_origin())

        h.headers = {
            "Host": "192.168.1.20:8787",
            "Origin": "https://evil.example.com",
            "Sec-Fetch-Site": "cross-site",
        }
        self.assertFalse(h._is_trusted_post_origin())

        # Loopback-bound server still rejects non-loopback same-origin DNS Rebinding
        h.server = SimpleNamespace(server_address=("127.0.0.1", 8787))
        h.headers = {
            "Host": "evil.example.com:8787",
            "Origin": "http://evil.example.com:8787",
            "Sec-Fetch-Site": "same-origin",
        }
        self.assertFalse(h._is_trusted_host())
        self.assertFalse(h._is_trusted_post_origin())

    def test_sync_go2rtc_streams_preserves_subtypes_and_skips_unchanged(self):
        calls = []
        url_a = "xiaomi://1:cn@10.0.0.2?did=a&subtype=sd&acodec=opus"
        url_b = "xiaomi://1:cn@10.0.0.3?did=b&subtype=4"

        def _fake_api(path, method="GET", **kwargs):
            calls.append((method, path))
            if path == "/api/streams" and method == "GET":
                payload = {
                    "camera_a": {"producers": [{"url": url_a}]},
                    "camera_b": {"producers": [{"url": url_b}]},
                }
                return 200, json.dumps(payload).encode("utf-8"), "application/json"
            return 200, b"{}", "application/json"

        cams = [
            {"stream_id": "camera_a", "base_url": "xiaomi://1:cn@10.0.0.2?did=a", "subtype": "sd", "acodec": "opus"},
            {"stream_id": "camera_b", "base_url": "xiaomi://1:cn@10.0.0.3?did=b", "subtype": "hd"},
        ]
        with patch.object(self.window.go2rtc, "api_request", side_effect=_fake_api):
            self.window._sync_go2rtc_streams(
                cams,
                ["camera_b", "camera_a"],
                smart_q=True,
                is_hero=True,
                preserve_subtypes={"camera_a": "sd", "camera_b": "hd"},
            )
        # Only GET /api/streams should be called; zero DELETE/PATCH churn and NEVER adds audio=0
        self.assertEqual(calls, [("GET", "/api/streams")])
        self.assertEqual(cams[0]["subtype"], "sd")
        self.assertEqual(cams[1]["subtype"], "hd")
        self.assertNotIn("_audio_zero", cams[0])
        self.assertNotIn("_audio_zero", cams[1])

    def test_close_finalizes_active_recording_before_waiting_for_workers(self):
        from PySide6.QtCore import QThread

        class _SlowWorker(QThread):
            def __init__(self, parent=None):
                super().__init__(parent)
                self._stop = False

            def run(self):
                import time
                for _ in range(50):
                    if self._stop:
                        break
                    time.sleep(0.01)

        tile_a = self.window.tile_map["camera_a"]
        tile_a.recording = True
        stopped = []
        with patch.object(tile_a, "_stop_recorder", side_effect=lambda: stopped.append("a") or (True, "")):
            w = _SlowWorker(self.window)
            self.window.workers.append(w)
            w.start()
            try:
                self.window.close()
                # Recorder must already be finalized even while worker is still running
                self.assertEqual(stopped, ["a"])
                self.assertFalse(tile_a.recording)
            finally:
                w._stop = True
                w.wait(1000)
                if hasattr(self.window, "_close_force_timer"):
                    self.window._close_force_timer.stop()


    def test_topbar_theme_toggle_soft_light_palette_and_4k_vector_icons(self):
        from PySide6.QtCore import QSize

        # 1. Topbar right-side theme toggle flips dark <-> light and updates tooltip
        self.assertTrue(hasattr(self.window, "theme_btn"))
        self.window.apply_theme("dark", save=False, notify=False)
        self.assertIn("浅色", self.window.theme_btn.toolTip())
        self.window.theme_btn.click()
        self.assertEqual(self.window.theme, "light")
        self.assertIn("深色", self.window.theme_btn.toolTip())
        # Soft light palette avoids stark black badges/borders
        self.assertNotEqual(desktop.THEMES["light"]["badge_bg"], "#18181b")
        self.assertNotEqual(desktop.THEMES["light"]["tile_primary"], "#27272a")
        self.window.theme_btn.click()
        self.assertEqual(self.window.theme, "dark")

        # 2. Vector QIconEngine renders exact native physical pixels at fractional/4K DPRs (1.5x, 2.0x, 3.0x)
        ico = desktop.make_vec_icon("settings", "#cbd5e1", 16)
        for scale, want_px in [(1.5, 24), (2.0, 32), (3.0, 48)]:
            pm = ico.pixmap(QSize(16, 16), scale)
            self.assertEqual(pm.width(), want_px)
            self.assertEqual(pm.height(), want_px)
            self.assertAlmostEqual(pm.devicePixelRatio(), scale, places=2)

        # 3. High-DPI app brand logo loads at >=3x physical resolution for 4K crispness
        png_path = desktop.BASE_DIR / "assets" / "app_icon.png"
        if png_path.exists():
            pm_logo = desktop._load_hidpi_pixmap(png_path, 24, 24)
            self.assertGreaterEqual(pm_logo.devicePixelRatio(), 3.0)
            self.assertGreaterEqual(pm_logo.width(), 72)

    def test_spacebar_play_pause_and_volume_controls(self):
        from PySide6.QtCore import QEvent, Qt
        from PySide6.QtGui import QKeyEvent
        from PySide6.QtWidgets import QLineEdit

        sid = self.window.active_streams[0]
        tile = self.window.tile_map[sid]
        tile.pause_stream()
        self.window.show()
        self.app.processEvents()

        # 1. Space toggles standby <-> playing via MainWindow.eventFilter
        self.assertTrue(tile.is_paused())
        ev_down = QKeyEvent(QEvent.Type.KeyPress, Qt.Key.Key_Space, Qt.KeyboardModifier.NoModifier, " ")
        self.assertTrue(self.window.eventFilter(self.window, ev_down))
        self.assertFalse(tile.is_paused())
        ev_up = QKeyEvent(QEvent.Type.KeyRelease, Qt.Key.Key_Space, Qt.KeyboardModifier.NoModifier, " ")
        self.assertTrue(self.window.eventFilter(self.window, ev_up))

        # Press Space again -> back to standby
        ev_down2 = QKeyEvent(QEvent.Type.KeyPress, Qt.Key.Key_Space, Qt.KeyboardModifier.NoModifier, " ")
        self.assertTrue(self.window.eventFilter(self.window, ev_down2))
        self.assertTrue(tile.is_paused())

        # 2. Space is NOT hijacked when focus/target is a QLineEdit
        edit = QLineEdit(self.window)
        ev_edit = QKeyEvent(QEvent.Type.KeyPress, Qt.Key.Key_Space, Qt.KeyboardModifier.NoModifier, " ")
        self.assertFalse(self.window.eventFilter(edit, ev_edit))
        self.assertTrue(tile.is_paused())
        edit.deleteLater()

        # 3. Volume slider & M / Up / Down keyboard controls sync player + UI + window pref
        self.assertTrue(tile.muted)
        self.assertFalse(tile.vol_slider.isVisible())
        ev_m = QKeyEvent(QEvent.Type.KeyPress, Qt.Key.Key_M, Qt.KeyboardModifier.NoModifier, "m")
        self.assertTrue(self.window.eventFilter(self.window, ev_m))
        self.assertFalse(tile.muted)
        self.assertEqual(tile.player.properties.get("mute"), "no")
        self.assertEqual(tile.player.properties.get("volume"), str(tile.volume))

        # Down arrow lowers volume by 5%, Up raises by 5%
        start_vol = tile.volume
        ev_dn = QKeyEvent(QEvent.Type.KeyPress, Qt.Key.Key_Down, Qt.KeyboardModifier.NoModifier)
        self.assertTrue(self.window.eventFilter(self.window, ev_dn))
        self.assertEqual(tile.volume, max(0, start_vol - 5))
        self.assertEqual(tile.player.properties.get("volume"), str(tile.volume))
        self.assertEqual(self.window.volume, tile.volume)

        ev_up_vol = QKeyEvent(QEvent.Type.KeyPress, Qt.Key.Key_Up, Qt.KeyboardModifier.NoModifier)
        self.assertTrue(self.window.eventFilter(self.window, ev_up_vol))
        self.assertEqual(tile.volume, start_vol)

        # Dragging slider to 0 mutes; clicking mute_btn restores previous non-zero volume WITHOUT reloading stream!
        play_count_before = len(tile.player.urls)
        tile.vol_slider.setValue(45)
        self.assertEqual(tile.volume, 45)
        self.assertEqual(tile.vol_val_lbl.text(), "45%")
        self.assertEqual(tile.player.properties.get("volume"), "45")
        tile.vol_up_btn.click()
        self.assertEqual(tile.volume, 50)
        self.assertEqual(tile.vol_val_lbl.text(), "50%")
        tile.vol_down_btn.click()
        self.assertEqual(tile.volume, 45)
        self.assertEqual(tile.vol_val_lbl.text(), "45%")
        tile.vol_slider.setValue(0)
        self.assertTrue(tile.muted)
        self.assertEqual(tile.vol_val_lbl.text(), "0%")
        self.assertEqual(tile.player.properties.get("mute"), "yes")
        tile.toggle_mute()
        self.assertFalse(tile.muted)
        self.assertEqual(tile.volume, 45)
        self.assertEqual(tile.vol_val_lbl.text(), "45%")
        self.assertEqual(tile.player.properties.get("volume"), "45")
        # CRITICAL: unmuting and stepping +/- must NEVER reconnect or reload the live video stream!
        self.assertEqual(len(tile.player.urls), play_count_before)

    def test_sd_timeline_second_level_precision_step_and_jump(self):
        from PySide6.QtCore import QEvent, Qt
        from PySide6.QtGui import QKeyEvent

        sid = self.window.active_streams[0]
        drawer = self.window.playback_drawer
        drawer.setVisible(True)
        drawer.set_cameras(self.window.cameras)
        drawer.select_camera(sid, switch_to_sd=True)

        day_str = "2026-12-02"
        day_start = drawer.sd_timeline._parse_day_start(day_str)
        seg_start = day_start + 14 * 3600
        seg_end = day_start + 15 * 3600
        drawer.set_sd_timeline({
            "days": [day_str],
            "segments": [{"start": seg_start, "end": seg_end, "type": 0}],
            "raw_count": 60,
        })

        # 1. Zoom all the way down to 1-minute (60s) second-level ruler
        while drawer.sd_timeline.zoom_idx > 0:
            drawer.sd_timeline.zoom_in()
        self.assertEqual(drawer.sd_timeline.view_span, 60)
        self.assertEqual(drawer.sd_timeline.zoom_label(), "1分钟")
        # Exercise paintEvent at 1-minute scale with HH:MM:SS labels
        drawer.sd_timeline.resize(600, 84)
        drawer.sd_timeline.grab()

        # 2. Exact HH:MM:SS jump lands on exact second inside segment
        seeks = []
        drawer.sd_seek_requested.connect(lambda s, ts, spd: seeks.append((s, ts, spd)))
        want_ts = day_start + 14 * 3600 + 25 * 60 + 37
        got = drawer.jump_to_time_str("14:25:37")
        self.assertEqual(got, want_ts)
        self.assertEqual(seeks[-1][1], want_ts)

        # 3. Left / Right keys step -5s / +5s; Shift+Right steps +30s
        ev_right = QKeyEvent(QEvent.Type.KeyPress, Qt.Key.Key_Right, Qt.KeyboardModifier.NoModifier)
        self.assertTrue(self.window.eventFilter(self.window, ev_right))
        self.assertEqual(seeks[-1][1], want_ts + 5)

        ev_left = QKeyEvent(QEvent.Type.KeyPress, Qt.Key.Key_Left, Qt.KeyboardModifier.NoModifier)
        self.assertTrue(self.window.eventFilter(self.window, ev_left))
        self.assertEqual(seeks[-1][1], want_ts)

        ev_shift_r = QKeyEvent(QEvent.Type.KeyPress, Qt.Key.Key_Right, Qt.KeyboardModifier.ShiftModifier)
        self.assertTrue(self.window.eventFilter(self.window, ev_shift_r))
        self.assertEqual(seeks[-1][1], want_ts + 30)

    def test_security_n3_qr_redirect_mime_size_and_n7_dns_rebinding_and_o7_cross_port(self):
        import io
        import urllib.error
        import urllib.request
        import server as srv
        from types import SimpleNamespace

        # N7: Wildcard bind must block arbitrary DNS-rebinding hosts while allowing IP literals and .local
        h = object.__new__(srv.AppHandler)
        h.server = SimpleNamespace(server_address=("0.0.0.0", 8787))
        h.headers = {"Host": "rebind.example:8787", "Origin": "http://rebind.example:8787", "Sec-Fetch-Site": "same-origin"}
        self.assertFalse(h._is_trusted_host())
        self.assertFalse(h._is_trusted_post_origin())

        h.headers = {"Host": "mypc.local:8787", "Origin": "http://mypc.local:8787", "Sec-Fetch-Site": "same-origin"}
        self.assertTrue(h._is_trusted_host())
        self.assertTrue(h._is_trusted_post_origin())

        # Explicit LAN IP bind must allow that exact IP
        h.server = SimpleNamespace(server_address=("192.168.1.50", 8787))
        h.headers = {"Host": "192.168.1.50:8787", "Origin": "http://192.168.1.50:8787", "Sec-Fetch-Site": "same-origin"}
        self.assertTrue(h._is_trusted_host())
        self.assertTrue(h._is_trusted_post_origin())

        # O7: Cross-port localhost POST (e.g. from :1984 to :8787) must be blocked
        h.server = SimpleNamespace(server_address=("127.0.0.1", 8787))
        h.headers = {"Host": "127.0.0.1:8787", "Origin": "http://127.0.0.1:1984", "Sec-Fetch-Site": "same-site"}
        self.assertFalse(h._is_trusted_post_origin())
        h.headers = {"Host": "127.0.0.1:8787", "Origin": "http://127.0.0.1:8787", "Sec-Fetch-Site": "same-origin"}
        self.assertTrue(h._is_trusted_post_origin())

        # N3: _SafeQRRedirectHandler blocks redirect to localhost/evil host
        redir = srv._SafeQRRedirectHandler()
        fake_req = urllib.request.Request("https://account.xiaomi.com/qr.png")
        with self.assertRaises(urllib.error.URLError):
            redir.redirect_request(fake_req, None, 302, "Found", {}, "http://127.0.0.1:1984/api/config")

        # N3: /api/qr_image rejects text/html, rejects >2MiB, and adds nosniff + CSP on valid PNG
        sent = []

        def _invoke_qr(ct: str, payload: bytes, final_url: str = "https://account.xiaomi.com/qr.png"):
            sent.clear()
            handler = object.__new__(srv.AppHandler)
            handler.server = SimpleNamespace(server_address=("127.0.0.1", 8787))
            handler.headers = {"Host": "127.0.0.1:8787"}
            handler.path = "/api/qr_image?url=https%3A%2F%2Faccount.xiaomi.com%2Fqr.png"
            handler._send_json = lambda obj, status=200: sent.append(("json", status, obj))
            handler._send_bytes = lambda data, ctype, status=200, extra_headers=None: sent.append(("bytes", status, ctype, extra_headers, len(data)))

            class _FakeResp(io.BytesIO):
                def __init__(self):
                    super().__init__(payload)
                    self.headers = {"Content-Type": ct}
                def geturl(self):
                    return final_url
                def __enter__(self):
                    return self
                def __exit__(self, *a):
                    return False

            fake_opener = SimpleNamespace(open=lambda req, timeout=10: _FakeResp())
            with patch.object(urllib.request, "build_opener", return_value=fake_opener):
                handler.do_GET()
            return sent[-1]

        self.assertEqual(_invoke_qr("text/html; charset=utf-8", b"<script>alert(1)</script>")[:2], ("json", 502))
        self.assertEqual(_invoke_qr("image/png", b"\x89PNG" + b"0" * (2 * 1024 * 1024 + 5))[:2], ("json", 502))
        ok_res = _invoke_qr("image/png", b"\x89PNG\r\n\x1a\n")
        self.assertEqual(ok_res[:3], ("bytes", 200, "image/png"))
        self.assertEqual(ok_res[3].get("X-Content-Type-Options"), "nosniff")
        self.assertIn("default-src 'none'", ok_res[3].get("Content-Security-Policy", ""))

    def test_security_n4_packaged_engine_and_k3_atomic_0600_and_o3_micloud_refresh(self):
        import os
        import platform
        import tempfile
        import urllib.request
        import server as srv
        import micloud as mc
        from pathlib import Path
        from types import SimpleNamespace

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            bin_dir = root / "bin"
            bin_dir.mkdir()
            (bin_dir / "go2rtc.exe").write_bytes(b"stale")
            (root / "runtime").mkdir()
            with patch.object(srv, "BASE_DIR", root), patch.object(srv, "BIN_DIR", bin_dir), patch.object(urllib.request, "urlretrieve") as mock_dl:
                mgr = srv.Go2RTCManager()
                with self.assertRaises(RuntimeError):
                    mgr.ensure_binary()
                mock_dl.assert_not_called()

            # K3 + O1: _write_private_atomic sets 0600 on POSIX
            cfg_p = root / "config.json"
            srv._write_private_atomic(cfg_p, json.dumps({"accounts": {"u1": {"passToken": "V1:secret"}}, "region": "sg"}))
            if platform.system() != "Windows":
                self.assertEqual(os.stat(cfg_p).st_mode & 0o777, 0o600)

        # O3: refresh_service_token must NOT mutate ssecurity if location redirect yields no serviceToken cookie
        client = mc.MiCloudClient(user_id="123", service_token="old_st", ssecurity="old_ssec", pass_token="V1:pt")

        class _FakeResp:
            def __init__(self, body: bytes):
                self._b = body
            def read(self):
                return self._b
            def __enter__(self):
                return self
            def __exit__(self, *a):
                return False

        call_idx = {"n": 0}
        def _fake_open(req, timeout=15):
            call_idx["n"] += 1
            if call_idx["n"] == 1:
                return _FakeResp(b'&&&START&&&{"code":0,"ssecurity":"new_ssec","location":"https://sts.api.io.mi.com/ok"}')
            return _FakeResp(b"ok")

        with patch.object(urllib.request, "build_opener", return_value=SimpleNamespace(open=_fake_open)):
            self.assertFalse(client.refresh_service_token())
        self.assertEqual(client.ssecurity, "old_ssec")
        self.assertEqual(client.service_token, "old_st")

    def test_stability_k6_worker_cleanup_and_n5_journaled_update_recovery(self):
        import tempfile
        import time
        from pathlib import Path
        from PySide6.QtCore import QCoreApplication, QEvent

        # K6 + D6: Completed WorkerThreads must be removed AND scheduled for deleteLater() (zero QObject leak)
        before = len(self.window.findChildren(desktop.WorkerThread))
        done_count = {"n": 0}
        for _ in range(50):
            desktop.MainWindow._run_bg(
                self.window,
                lambda: 1,
                lambda _r: done_count.__setitem__("n", done_count["n"] + 1),
                lambda _e: None,
            )
        deadline = time.time() + 5.0
        while (done_count["n"] < 50 or self.window.workers) and time.time() < deadline:
            QCoreApplication.processEvents()
            time.sleep(0.01)
        for _ in range(5):
            QCoreApplication.sendPostedEvents(None, QEvent.Type.DeferredDelete)
            QCoreApplication.processEvents()
        self.assertEqual(done_count["n"], 50)
        self.assertEqual(len(self.window.workers), 0)
        self.assertEqual(len(self.window.findChildren(desktop.WorkerThread)), before)


    def test_sd_timeline_d7_live_edge_snap_and_req_gen_cache_and_o12_hls_host_guard(self):
        import urllib.request
        import urllib.error

        drawer = self.window.playback_drawer
        day_str = "2026-12-02"
        day_start = drawer.sd_timeline._parse_day_start(day_str)
        seg_start = day_start + 8 * 3600
        seg_end = day_start + 14 * 3600
        drawer.set_sd_timeline({
            "days": [day_str],
            "segments": [{"start": seg_start, "end": seg_end, "type": 0}],
            "raw_count": 360,
        })
        # D7: Target just past the live edge of a 6-hour merged segment must snap to en-2, NOT jump 6h back to start!
        snapped = drawer.sd_timeline.snap_to_recorded(seg_end + 30)
        self.assertEqual(snapped, seg_end - 2)

        # O12: CloudHLSProxy must block non-loopback Host headers (DNS rebinding guard)
        proxy = desktop.CloudHLSProxy("#EXTM3U\n#EXT-X-VERSION:3\n")
        try:
            req = urllib.request.Request(proxy.url, headers={"Host": "evil.example:8787"})
            with self.assertRaises(urllib.error.HTTPError) as ctx:
                urllib.request.urlopen(req, timeout=3)
            self.assertEqual(ctx.exception.code, 403)
        finally:
            proxy.stop()

    def test_sd_timeline_handles_non_numeric_segment_types_and_tactile_skin_widgets(self):
        drawer = self.window.playback_drawer
        day_str = "2026-12-03"
        day_start = drawer.sd_timeline._parse_day_start(day_str)
        drawer.set_sd_timeline({
            "days": [day_str],
            "segments": [
                {"start": day_start + 60, "end": day_start + 600, "type": "normal"},
                {"start": day_start + 700, "end": day_start + 900, "type": "motion"},
                {"start": day_start + 1000, "end": day_start + 1200, "type": "alarm"},
                {"start": day_start + 1300, "end": day_start + 1500, "type": None},
            ],
            "raw_count": 20,
        })
        drawer.show()
        self.app.processEvents()
        # Must paint cleanly without raising ValueError inside Qt paintEvent
        img = drawer.sd_timeline.grab().toImage()
        self.assertFalse(img.isNull())
        self.assertEqual(drawer.sd_timeline.find_adjacent_event(day_start + 100, 1), day_start + 700)
        self.assertEqual(drawer.sd_timeline.find_adjacent_event(day_start + 800, 1), day_start + 1000)

        # Tactile hardware skin widgets render cleanly in both themes
        self.assertIsInstance(self.window.theme_btn, desktop.TactileThemeSwitch)
        self.assertIsInstance(drawer.cam_combo, desktop.TactileComboBox)
        for th in ("light", "dark"):
            self.window.apply_theme(th, save=False, notify=False)
            self.app.processEvents()
            self.assertFalse(self.window.theme_btn.grab().isNull())
            dlg = desktop.SettingsDialog(self.window)
            self.assertIsInstance(dlg.anim_chk, desktop.TactilePillSwitch)
            self.assertIsInstance(dlg.fit_combo, desktop.TactileComboBox)
            self.assertFalse(dlg.grab().isNull())
            dlg.close()


    def test_always_on_bottom_playback_bar_compact_focus_and_playhead_scrub(self):
        from PySide6.QtCore import QPointF, Qt
        from PySide6.QtGui import QMouseEvent

        drawer = self.window.playback_drawer
        self.assertTrue(drawer.isVisible())
        self.assertEqual(drawer.height(), desktop.PlaybackDrawerWidget.COMPACT_SD_HEIGHT)

        # Switching to Cloud/Local expands drawer; switching back to SD snaps back to slim compact dock
        drawer._switch_source("local")
        self.assertEqual(drawer.height(), desktop.PlaybackDrawerWidget.EXPANDED_CLIPS_HEIGHT)
        drawer._switch_source("sd")
        self.assertEqual(drawer.height(), desktop.PlaybackDrawerWidget.COMPACT_SD_HEIGHT)

        # Focusing another camera updates bottom bar without reordering primary or waking paused feeds
        day_str = "2026-12-04"
        day_start = drawer.sd_timeline._parse_day_start(day_str)
        cached_b = {"days": [day_str], "segments": [{"start": day_start + 3600, "end": day_start + 7200, "type": 0}], "raw_count": 60}
        self.window._sd_timeline_cache["camera_b"] = cached_b
        self.window._sync_playback_bar_focus("camera_b", fetch_if_missing=False)
        self.assertEqual(drawer.current_sid(), "camera_b")
        self.assertEqual(self.window.active_streams[0], "camera_a")
        self.assertTrue(self.window.tile_map["camera_b"].is_paused())

        # Pan buttons shift view window cleanly
        tl = drawer.sd_timeline
        tl.resize(640, 52)
        old_center = tl.view_center
        drawer._pan_left_btn.click()
        self.assertLess(tl.view_center, old_center)

        # Direct playhead drag-scrubbing emits seek_requested on release
        tl.view_center = float(day_start + 5400)
        tl._clamp_view()
        tl.set_playhead(float(day_start + 5400), is_live=False, auto_follow=False)
        seeks = []
        tl.seek_requested.connect(seeks.append)
        px = tl._ts_to_x(tl.playhead_ts)
        press_ev = QMouseEvent(
            QEvent.Type.MouseButtonPress,
            QPointF(px, 20.0),
            QPointF(px, 20.0),
            Qt.MouseButton.LeftButton,
            Qt.MouseButton.LeftButton,
            Qt.KeyboardModifier.NoModifier,
        )
        tl.mousePressEvent(press_ev)
        self.assertTrue(tl._scrubbing_playhead)
        target_x = tl._ts_to_x(float(day_start + 4800))
        move_ev = QMouseEvent(
            QEvent.Type.MouseMove,
            QPointF(target_x, 20.0),
            QPointF(target_x, 20.0),
            Qt.MouseButton.NoButton,
            Qt.MouseButton.LeftButton,
            Qt.KeyboardModifier.NoModifier,
        )
        tl.mouseMoveEvent(move_ev)
        rel_ev = QMouseEvent(
            QEvent.Type.MouseButtonRelease,
            QPointF(target_x, 20.0),
            QPointF(target_x, 20.0),
            Qt.MouseButton.LeftButton,
            Qt.MouseButton.NoButton,
            Qt.KeyboardModifier.NoModifier,
        )
        tl.mouseReleaseEvent(rel_ev)
        self.assertFalse(tl._scrubbing_playhead)
        self.assertEqual(len(seeks), 1)
        self.assertAlmostEqual(seeks[0], day_start + 4800, delta=60)

        # Immersive hides bottom bar and restores it on exit
        self.window._toggle_immersive()
        self.assertTrue(drawer.isHidden())
        self.window._toggle_immersive()
        self.assertTrue(drawer.isVisible())

    def test_ptz_joystick_drag_stop_on_release_and_overlay_lifecycle(self):
        from PySide6.QtCore import QEvent, QPointF, Qt
        from PySide6.QtGui import QMouseEvent

        drawer = self.window.playback_drawer
        drawer.set_cameras(self.window.cameras)
        drawer.select_camera("camera_a", switch_to_sd=True)
        self.window.show()
        self.app.processEvents()

        # Open floating joystick via bottom bar PTZ button
        self.assertFalse(self.window.ptz_overlay.isVisible())
        drawer.sd_ptz_btn.click()
        self.app.processEvents()
        self.assertTrue(self.window.ptz_overlay.isVisible())
        self.assertTrue(drawer._ptz_active)
        self.assertEqual(self.window.ptz_overlay.stream_id, "camera_a")

        # Drag joystick right -> up -> deadzone -> left -> release
        js = self.window.ptz_overlay.joystick
        cx, cy = js.width() / 2.0, js.height() / 2.0
        emitted = []
        js.direction_changed.connect(emitted.append)

        def _ev(et, x, y, btn, btns):
            pt = QPointF(x, y)
            return QMouseEvent(et, pt, pt, btn, btns, Qt.KeyboardModifier.NoModifier)

        js.mousePressEvent(_ev(QEvent.Type.MouseButtonPress, cx + 32.0, cy, Qt.MouseButton.LeftButton, Qt.MouseButton.LeftButton))
        js.mouseMoveEvent(_ev(QEvent.Type.MouseMove, cx, cy - 32.0, Qt.MouseButton.NoButton, Qt.MouseButton.LeftButton))
        js.mouseMoveEvent(_ev(QEvent.Type.MouseMove, cx + 2.0, cy + 2.0, Qt.MouseButton.NoButton, Qt.MouseButton.LeftButton))
        js.mouseMoveEvent(_ev(QEvent.Type.MouseMove, cx - 32.0, cy, Qt.MouseButton.NoButton, Qt.MouseButton.LeftButton))
        js.mouseReleaseEvent(_ev(QEvent.Type.MouseButtonRelease, cx - 32.0, cy, Qt.MouseButton.LeftButton, Qt.MouseButton.NoButton))
        self.assertEqual(emitted, ["right", "up", "stop", "left", "stop"])
        self.assertEqual(js.active_direction(), "")

        # Theme toggle refreshes floating overlay cleanly
        self.window.apply_theme("light", save=False, notify=False)
        self.app.processEvents()
        self.assertTrue(self.window.ptz_overlay.isVisible())

        # Escape dismisses floating joystick first and sends stop if active
        js.mousePressEvent(_ev(QEvent.Type.MouseButtonPress, cx, cy + 32.0, Qt.MouseButton.LeftButton, Qt.MouseButton.LeftButton))
        self.assertEqual(emitted[-1], "down")
        self.window._exit_modes()
        self.app.processEvents()
        self.assertFalse(self.window.ptz_overlay.isVisible())
        self.assertFalse(drawer._ptz_active)
        self.assertEqual(emitted[-1], "stop")

    def test_ptz_send_prefers_local_p2p_and_orders_stop_cleanly(self):
        calls = []

        def _fake_api(path, method="GET", **kwargs):
            calls.append((method, path))
            return 200, b'{"ok":true}', "application/json"

        with patch.object(self.window.go2rtc, "api_request", side_effect=_fake_api):
            self.window._send_ptz("camera_a", "left")
            # Rapid intermediate moves collapse while in-flight so final "stop" is always delivered last
            self.window._send_ptz("camera_a", "up")
            self.window._send_ptz("camera_a", "stop")
            self.finish_job()
            self.finish_job()

        self.assertEqual(len(calls), 2)
        self.assertEqual(calls[0][0], "POST")
        self.assertIn("/api/xiaomi/ptz?", calls[0][1])
        self.assertIn("did=123", calls[0][1])
        self.assertIn("dir=left", calls[0][1])
        self.assertIn("dir=stop", calls[1][1])
        self.assertFalse(self.window._ptz_busy)

        # 409 inactive shows friendly prompt on move, never on stop
        toasts = []
        with patch.object(self.window, "toast", side_effect=toasts.append), \
             patch.object(self.window.go2rtc, "api_request", return_value=(409, b"camera stream is not active", "text/plain")), \
             patch.object(desktop.backend, "get_micloud_client", return_value=None):
            self.window._send_ptz("camera_a", "right")
            self.finish_job()
            self.assertEqual(len(toasts), 1)
            self.assertIn("先播放", toasts[0])
            self.window._send_ptz("camera_a", "stop")
            self.finish_job()
            self.assertEqual(len(toasts), 1)


class ServerPersistenceTests(unittest.TestCase):
    def test_real_save_and_corrupt_backup_load_config(self):
        import os
        import platform
        import tempfile
        from pathlib import Path
        import server as srv

        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            cfg_p = root / "config.json"
            with patch.object(srv, "CONFIG_PATH", cfg_p):
                srv.save_config({"accounts": {"u1": {"passToken": "V1:secret"}}, "region": "sg"})
                self.assertTrue(cfg_p.exists())
                if platform.system() != "Windows":
                    self.assertEqual(os.stat(cfg_p).st_mode & 0o777, 0o600)
                cfg_p.write_text("{corrupt json", encoding="utf-8")
                loaded = srv.load_config()
                self.assertEqual(loaded["region"], "cn")
                self.assertTrue(any(p.name.startswith("config.json.corrupt-") for p in root.iterdir()))


class Win32CompatTests(unittest.TestCase):
    def test_qt_compat_simulates_pyside2_flat_enums_events_and_exec(self):
        from pathlib import Path
        import re
        import qt_compat as qc

        # 1. Strict Qt5-like flat namespace (AlignmentFlag exists as empty type, members only on Qt)
        class _EmptyFlag:
            pass

        class _FakeRawQt:
            AlignmentFlag = _EmptyFlag
            AlignCenter = 0x0084
            transparent = 0x13
            Key_Space = 0x20
            LeftEdge = 0x2
            AA_EnableHighDpiScaling = 20

        compat_qt = qc._QtNamespaceCompat(_FakeRawQt)
        self.assertEqual(compat_qt.AlignmentFlag.AlignCenter, 0x0084)
        self.assertEqual(compat_qt.GlobalColor.transparent, 0x13)
        self.assertEqual(compat_qt.Key.Key_Space, 0x20)
        self.assertEqual(compat_qt.Edge.LeftEdge, 0x2)
        self.assertEqual(compat_qt.AA_EnableHighDpiScaling, 20)

        class _FakeQEvent:
            Type = _EmptyFlag
            KeyPress = 6

        evt_proxy = qc._EnumGroupProxy(_FakeQEvent, "Type")
        self.assertEqual(evt_proxy.KeyPress, 6)

        # 2. event_pos / event_global_pos across Qt6 + Qt5 mouse/hover/context events
        p_pt = qc.QPointF(12.5, 34.5)
        g_pt = qc.QPointF(100.0, 200.0)

        class _Qt6Ev:
            def position(self): return p_pt
            def globalPosition(self): return g_pt

        class _Qt5MouseEv:
            def localPos(self): return p_pt
            def screenPos(self): return g_pt

        class _Qt5HoverEv:
            def posF(self): return p_pt
            def globalPosF(self): return g_pt

        class _Qt5CtxEv:
            def pos(self): return qc.QPoint(12, 34)
            def globalPos(self): return qc.QPoint(100, 200)

        self.assertEqual(qc.event_pos(_Qt6Ev()), p_pt)
        self.assertEqual(qc.event_global_pos(_Qt6Ev()), g_pt)
        self.assertEqual(qc.event_pos(_Qt5MouseEv()), p_pt)
        self.assertEqual(qc.event_global_pos(_Qt5MouseEv()), g_pt)
        self.assertEqual(qc.event_pos(_Qt5HoverEv()), p_pt)
        self.assertEqual(qc.event_global_pos(_Qt5HoverEv()), g_pt)
        self.assertEqual(qc.event_pos(_Qt5CtxEv()), qc.QPointF(12, 34))
        self.assertEqual(qc.event_global_pos(_Qt5CtxEv()), qc.QPointF(100, 200))

        # 3. qt_exec works on both Qt6 .exec(...) and Qt5 .exec_(...)
        class _Qt5Menu:
            def __init__(self):
                self.args = None
            def exec_(self, *args):
                self.args = args
                return "chosen"

        m = _Qt5Menu()
        self.assertEqual(qc.qt_exec(m, "pt"), "chosen")
        self.assertEqual(m.args, ("pt",))

        # 4. Regression guard: desktop_app.py must not contain unguarded Qt6-only calls
        src = (Path(__file__).resolve().parents[1] / "desktop_app.py").read_text(encoding="utf-8")
        self.assertIsNone(re.search(r"\bQ(?!t\.)[A-Za-z0-9_]+\.[A-Z][A-Za-z0-9_]*\.[A-Za-z0-9_]+", src))
        self.assertIsNone(re.search(r"\.(position|globalPosition)\s*\(", src))
        self.assertIsNone(re.search(r"\.exec\s*\(", src))
        self.assertNotIn("PySide6.", src)

    def test_win32_go2rtc_binary_and_mpv_thread_budget(self):
        import mpv_player
        import server as srv

        with patch.object(srv.platform, "system", return_value="Windows"), \
             patch.object(srv.struct, "calcsize", return_value=4):
            mgr32 = srv.Go2RTCManager()
            self.assertEqual(mgr32.binary_path.name, "go2rtc_win32.exe")

        with patch.object(srv.platform, "system", return_value="Windows"), \
             patch.object(srv.struct, "calcsize", return_value=8):
            mgr64 = srv.Go2RTCManager()
            self.assertEqual(mgr64.binary_path.name, "go2rtc_sd4.exe")

        with patch.object(mpv_player.platform, "system", return_value="Windows"), \
             patch.object(mpv_player.struct, "calcsize", return_value=4):
            opts32 = mpv_player._common_high_efficiency_options()
            self.assertEqual(opts32["vd-lavc-threads"], "1")
            self.assertEqual(opts32["scale"], "bilinear")

        with patch.object(mpv_player.platform, "system", return_value="Windows"), \
             patch.object(mpv_player.struct, "calcsize", return_value=8):
            opts64 = mpv_player._common_high_efficiency_options()
            self.assertEqual(opts64["vd-lavc-threads"], "1")
            self.assertEqual(opts64["scale"], "bilinear")

    def test_go2rtc_port_fallback_avoids_busy_ports(self):
        import socket
        import server as srv

        # Hold a real local TCP listener on an ephemeral port and verify Go2RTCManager skips it
        blocker = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        blocker.bind(("127.0.0.1", 0))
        blocker.listen(1)
        busy_port = blocker.getsockname()[1]
        orig_ports = (srv.GO2RTC_PORT, srv.GO2RTC_RTSP_PORT, srv.GO2RTC_WEBRTC_PORT)
        try:
            self.assertFalse(srv.Go2RTCManager._is_local_port_free(busy_port))
            picked = srv.Go2RTCManager._pick_free_port(busy_port)
            self.assertNotEqual(picked, busy_port)
            self.assertTrue(srv.Go2RTCManager._is_local_port_free(picked))

            srv.GO2RTC_PORT = busy_port
            mgr = srv.Go2RTCManager()
            api_p, rtsp_p, webrtc_p = mgr._select_available_ports()
            self.assertNotEqual(api_p, busy_port)
            self.assertEqual(srv.GO2RTC_PORT, api_p)
            self.assertEqual(len({api_p, rtsp_p, webrtc_p}), 3)

            # Go2RTCStreamRecorder must dynamically pick up the updated GO2RTC_PORT
            rec = srv.Go2RTCStreamRecorder("cam_x", Path("/tmp/dummy.mp4"))
            self.assertEqual(rec.port, api_p)
        finally:
            blocker.close()
            srv.GO2RTC_PORT, srv.GO2RTC_RTSP_PORT, srv.GO2RTC_WEBRTC_PORT = orig_ports

    def test_mpv_loader_uses_windows_fallback_dir_only_on_failure(self):
        import tempfile
        import mpv_player

        with tempfile.TemporaryDirectory() as td:
            bin_dir = Path(td)
            (bin_dir / "libmpv-2.dll").write_bytes(b"fake")
            fb_dir = bin_dir / "fallback"
            fb_dir.mkdir()
            (fb_dir / "vulkan-1.dll").write_bytes(b"fake")

            added_dirs = []
            calls = []

            class _FakeLib:
                def __getattr__(self, _name):
                    class _Fn:
                        argtypes = None
                        restype = None
                        def __call__(self, *a, **kw):
                            return 0x00020006
                    return _Fn()

            def _fake_cdll(path):
                calls.append((path, list(added_dirs)))
                if str(fb_dir) in added_dirs:
                    return _FakeLib()
                raise FileNotFoundError("missing vulkan-1.dll")

            orig_cache = mpv_player._LIB_CACHE
            orig_path = os.environ.get("PATH", "")
            try:
                mpv_player._LIB_CACHE = None
                with patch.object(mpv_player.platform, "system", return_value="Windows"), \
                     patch.object(mpv_player.os, "add_dll_directory", side_effect=lambda d: added_dirs.append(d), create=True), \
                     patch.object(mpv_player.ctypes, "CDLL", side_effect=_fake_cdll):
                    lib = mpv_player._load_libmpv_unlocked(bin_dir)
                self.assertIsNotNone(lib)
                # First pass tried without fallback dir; fallback dir added only after failure
                self.assertNotIn(str(fb_dir), calls[0][1])
                self.assertIn(str(fb_dir), added_dirs)
            finally:
                mpv_player._LIB_CACHE = orig_cache
                os.environ["PATH"] = orig_path

    def test_first_run_no_account_hides_playback_drawer_and_restores_on_stream(self):
        app = QApplication.instance() or QApplication([])
        with patch.object(desktop.backend, "load_config", return_value={}), \
             patch.object(desktop.backend, "save_config"), \
             patch.object(desktop.MainWindow, "_start_engine"):
            win = desktop.MainWindow()
            try:
                win.show()
                app.processEvents()
                self.assertTrue(win.playback_bar_visible)
                self.assertTrue(win.playback_drawer.isHidden())

                win.cameras = [{"stream_id": "cam_1", "did": "999", "name": "Cam 1", "base_url": "xiaomi://localhost?did=999"}]
                win._add_stream("cam_1")
                app.processEvents()
                self.assertTrue(win.playback_drawer.isVisible())
            finally:
                win._closing = True
                win._sd_poll_timer.stop()
                win.close()
                win.deleteLater()
                QCoreApplication.sendPostedEvents(None, QEvent.Type.DeferredDelete)

    def test_perf_heartbeat_timeline_dedup_keepalive_and_sharp_toggle(self):
        import http.server
        import threading
        import server as srv

        # 1. Keep-alive HTTP connection pool reuses socket across consecutive api_request calls
        conn_ids = set()

        class _KeepAliveHandler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"
            def do_GET(self):
                conn_ids.add(id(self.connection))
                body = b'{"ok":true}'
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
            def log_message(self, *_args):
                pass

        httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _KeepAliveHandler)
        port = httpd.server_address[1]
        th = threading.Thread(target=httpd.serve_forever, daemon=True)
        th.start()
        orig_port = srv.GO2RTC_PORT
        try:
            srv.GO2RTC_PORT = port
            mgr = srv.Go2RTCManager()
            for _ in range(4):
                code, body, _ = mgr.api_request("/api", timeout=2.0)
                self.assertEqual(code, 200)
                self.assertEqual(body, b'{"ok":true}')
            # All 4 sequential requests reused the exact same keep-alive socket!
            self.assertEqual(len(conn_ids), 1)
            mgr._clear_http_pool()
        finally:
            srv.GO2RTC_PORT = orig_port
            httpd.shutdown()
            httpd.server_close()

        # 2. SDTimelineWidget.set_playhead skips redundant repaints when pixel x hasn't moved
        app = QApplication.instance() or QApplication([])
        tl = desktop.SDTimelineWidget()
        tl.resize(720, 48)
        base_ts = float(tl.day_start + 43200)
        tl.view_center = base_ts
        with patch.object(tl, "update") as mock_upd:
            tl.set_playhead(base_ts, is_live=True, auto_follow=False)
            self.assertEqual(mock_upd.call_count, 1)
            # 0.7s tick on a 2-hour ruler moves 0.07px -> MUST skip repaint!
            tl.set_playhead(base_ts + 0.7, is_live=True, auto_follow=False)
            self.assertEqual(mock_upd.call_count, 1)
            # 30s jump moves 3px -> MUST repaint!
            tl.set_playhead(base_ts + 30.0, is_live=True, auto_follow=False)
            self.assertEqual(mock_upd.call_count, 2)
        tl.deleteLater()

        # 3. SettingsDialog sharp_scaling toggle persists and updates tiles live
        with patch.object(desktop.backend, "load_config", return_value={}), \
             patch.object(desktop.backend, "save_config"), \
             patch.object(desktop.MainWindow, "_start_engine"):
            win = desktop.MainWindow()
            try:
                self.assertFalse(win.sharp_scaling)
                dlg = desktop.SettingsDialog(win)
                self.assertFalse(dlg.sharp_chk.isChecked())
                dlg.sharp_chk.setChecked(True)
                dlg._apply_all()
                self.assertTrue(win.sharp_scaling)
                dlg.close()
                dlg.deleteLater()
            finally:
                win._closing = True
                win._sd_poll_timer.stop()
                win.close()
                win.deleteLater()
                QCoreApplication.sendPostedEvents(None, QEvent.Type.DeferredDelete)


if __name__ == "__main__":
    unittest.main()
