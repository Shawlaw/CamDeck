import unittest
import urllib.parse

import server


class DualLensCameraTests(unittest.TestCase):
    def test_known_and_override_detection(self) -> None:
        self.assertTrue(server.is_dual_lens_camera("isa.camera.hlmax", "1001"))
        self.assertTrue(server.is_dual_lens_camera("ISA.CAMERA.HLMAX", "1001"))
        self.assertTrue(server.is_dual_lens_camera("chuangmi.camera.72ac1", "1002"))
        self.assertTrue(server.is_dual_lens_camera("xiaomi.camera.c500dual", "1003"))
        self.assertFalse(server.is_dual_lens_camera("chuangmi.camera.079ac1", "1004"))
        self.assertFalse(server.is_dual_lens_camera("madv.cateye.dual1", "1005"))

        # Manual override via camera_meta takes priority in both directions
        self.assertTrue(
            server.is_dual_lens_camera("chuangmi.camera.079ac1", "1004", {"1004": {"dual_lens": True}})
        )
        self.assertFalse(
            server.is_dual_lens_camera("isa.camera.hlmax", "1001", {"1001": {"dual_lens": False}})
        )

    def test_expand_dual_lens_idempotent_and_toggle(self) -> None:
        raw_cams = [
            {
                "stream_id": "cam_9001",
                "name": "客厅双摄",
                "did": "9001",
                "model": "isa.camera.hlmax",
                "local_ip": "192.168.1.50",
                "online": True,
                "base_url": "xiaomi://12345:cn@192.168.1.50?did=9001&model=isa.camera.hlmax",
                "subtype": "hd",
                "ptz": True,
                "rtsp_url": f"rtsp://127.0.0.1:{server.GO2RTC_RTSP_PORT}/cam_9001",
            },
            {
                "stream_id": "cam_9002",
                "name": "书房单摄",
                "did": "9002",
                "model": "chuangmi.camera.079ac1",
                "local_ip": "192.168.1.51",
                "online": True,
                "base_url": "xiaomi://12345:cn@192.168.1.51?did=9002&model=chuangmi.camera.079ac1",
                "subtype": "hd",
                "ptz": True,
                "rtsp_url": f"rtsp://127.0.0.1:{server.GO2RTC_RTSP_PORT}/cam_9002",
            },
        ]

        expanded = server.expand_dual_lens_cameras(raw_cams, {})
        self.assertEqual([c["stream_id"] for c in expanded], ["cam_9001", "cam_9001_ch2", "cam_9002"])

        ptz_cam, fixed_cam, single_cam = expanded
        self.assertEqual(ptz_cam["name"], "客厅双摄 · 云台")
        self.assertEqual(ptz_cam["channel"], "")
        self.assertEqual(ptz_cam["lens_role"], "ptz")
        self.assertTrue(ptz_cam["ptz"])
        self.assertTrue(ptz_cam["dual_lens"])

        self.assertEqual(fixed_cam["name"], "客厅双摄 · 固定")
        self.assertEqual(fixed_cam["channel"], "2")
        self.assertEqual(fixed_cam["lens_role"], "fixed")
        self.assertFalse(fixed_cam["ptz"])
        self.assertTrue(fixed_cam["dual_lens"])
        self.assertTrue(fixed_cam["rtsp_url"].endswith("/cam_9001_ch2"))
        qs = urllib.parse.parse_qs(urllib.parse.urlparse(fixed_cam["base_url"]).query)
        self.assertEqual(qs.get("channel"), ["2"])
        self.assertEqual(qs.get("did"), ["9001"])

        self.assertEqual(single_cam["name"], "书房单摄")
        self.assertFalse(single_cam["dual_lens"])
        self.assertEqual(single_cam["channel"], "")

        # Idempotency: re-expanding already-expanded list produces identical result
        expanded_twice = server.expand_dual_lens_cameras(expanded, {})
        self.assertEqual(expanded_twice, expanded)

        # Disabling dual_lens collapses cleanly and restores original name
        collapsed = server.expand_dual_lens_cameras(expanded_twice, {"9001": {"dual_lens": False}})
        self.assertEqual([c["stream_id"] for c in collapsed], ["cam_9001", "cam_9002"])
        self.assertEqual(collapsed[0]["name"], "客厅双摄")
        self.assertFalse(collapsed[0]["dual_lens"])

        # Re-enabling restores clean dual-lens split
        reenabled = server.expand_dual_lens_cameras(collapsed, {"9001": {"dual_lens": True}})
        self.assertEqual(reenabled, expanded)


if __name__ == "__main__":
    unittest.main()
