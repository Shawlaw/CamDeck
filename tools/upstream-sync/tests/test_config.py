"""Strict configuration loading and the trusted allowlist (fail-closed)."""

from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

import support
from support import note

import config as consumer_config

SHIPPED_CONFIG = support.TOOL_DIR / "config.toml"
SHIPPED_POLICY = support.TOOL_DIR / "policy.toml"


class ShippedConfigTests(unittest.TestCase):
    def test_g01_shipped_config_and_policy_load(self) -> None:
        config, policy = consumer_config.load_config_and_policy(SHIPPED_CONFIG, SHIPPED_POLICY)
        note("ASSERT the shipped config.toml + policy.toml load and cross-check")
        self.assertEqual(config.repository, "Shawlaw/CamDeck")
        self.assertEqual(config.execution_owner, "disabled")
        self.assertEqual([upstream.id for upstream in config.upstreams], ["camdeck", "go2rtc"])
        self.assertEqual(config.upstreams[0].repository, "lovemelong1/CamDeck")
        self.assertEqual(config.upstreams[1].repository, "AlexxIT/go2rtc")
        self.assertEqual(policy.max_commits_per_task, 250)
        self.assertEqual(policy.rate_limit.min_cooldown_seconds, 60)
        self.assertIn("lovemelong1/CamDeck", policy.allowlist_repositories)

    def test_g02_shipped_config_is_authority_shaped(self) -> None:
        # The authority loader rejects unknown keys at every level; our file must only
        # contain keys from the authority schema (policy.toml holds the rest).
        import tomllib

        document = tomllib.loads(SHIPPED_CONFIG.read_text(encoding="utf-8"))
        note("ASSERT config.toml root keys are exactly the authority's schema keys")
        self.assertEqual(
            set(document),
            {"schema_version", "repository", "scan_owner", "execution_owner", "priority",
             "state_mode", "watch", "upstream"},
        )
        self.assertEqual(set(document["watch"]), {"interval_hours"})
        for entry in document["upstream"]:
            self.assertEqual(set(entry), {"id", "repository", "ref", "track", "baseline"})


class StrictLoaderTests(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self._tmp.cleanup)
        self.root = Path(self._tmp.name)

    def load(self, **overrides):
        path = support.write_config(self.root / "config.toml", **overrides)
        return consumer_config.load_config(path)

    def test_g03_unknown_key_rejected(self) -> None:
        path = support.write_config(self.root / "config.toml")
        text = path.read_text(encoding="utf-8") + "\n[unknown]\nx = 1\n"
        path.write_text(text, encoding="utf-8")
        note("ASSERT an unknown config key is refused (typos cannot change policy)")
        with self.assertRaises(consumer_config.ConfigError):
            consumer_config.load_config(path)

    def test_g04_self_monitoring_rejected(self) -> None:
        note("ASSERT a repository may not monitor itself")
        with self.assertRaises(consumer_config.ConfigError):
            self.load(repository=support.TARGET_REPO, upstream_repo=support.TARGET_REPO)

    def test_g05_bad_ref_rejected(self) -> None:
        note("ASSERT a non-full ref is refused")
        with self.assertRaises(consumer_config.ConfigError):
            self.load(ref="main")

    def test_g06_duplicate_upstream_ids_rejected(self) -> None:
        path = support.write_config(self.root / "config.toml")
        text = path.read_text(encoding="utf-8")
        second = text[text.index("[[upstream]]"):].replace('id = "camdeck"', 'id = "CAMDeck"')
        path.write_text(text + "\n" + second, encoding="utf-8")
        note("ASSERT duplicate upstream ids are refused (case-insensitive)")
        with self.assertRaises(consumer_config.ConfigError):
            consumer_config.load_config(path)

    def test_g07_allowlist_mismatch_rejected(self) -> None:
        config_path = support.write_config(self.root / "config.toml")
        policy_path = support.write_policy(self.root / "policy.toml", repositories=("Other/Repo",))
        note("ASSERT a config upstream outside the allowlist is refused at load time")
        with self.assertRaises(consumer_config.ConfigError):
            consumer_config.load_config_and_policy(config_path, policy_path)

    def test_g08_policy_bounds(self) -> None:
        config_path = support.write_config(self.root / "config.toml")
        policy_path = support.write_policy(
            self.root / "policy.toml",
            min_cooldown_seconds=7200,
            max_retry_after_seconds=60,
        )
        note("ASSERT policy rate-limit bounds are validated")
        with self.assertRaises(consumer_config.ConfigError):
            consumer_config.load_config_and_policy(config_path, policy_path)

    def test_g09_policy_unknown_key_and_bad_scan_window(self) -> None:
        policy_path = support.write_policy(self.root / "policy.toml")
        text = policy_path.read_text(encoding="utf-8").replace(
            "max_commits_per_task = 250", "max_commits_per_task = 999"
        )
        policy_path.write_text(text, encoding="utf-8")
        note("ASSERT the scan window is bounded by the contract's 250-commit limit")
        with self.assertRaises(consumer_config.ConfigError):
            consumer_config.load_policy(policy_path)
        policy_path.write_text(text + "\n[extra]\nflag = true\n", encoding="utf-8")
        with self.assertRaises(consumer_config.ConfigError):
            consumer_config.load_policy(policy_path)


    def test_g10_allowlist_refs_must_be_fully_qualified(self) -> None:
        policy_path = support.write_policy(self.root / "policy.toml", refs='"default"')
        note("ASSERT policy.toml allowlist refs cannot be 'default' (resolved before the check)")
        with self.assertRaises(consumer_config.ConfigError):
            consumer_config.load_policy(policy_path)

    def test_g11_resolved_ref_check(self) -> None:
        policy = consumer_config.load_policy(
            support.write_policy(self.root / "policy.toml")
        )
        note("ASSERT the policy exposes a full-ref allowlist check for resolved defaults")
        policy.check_resolved_ref("refs/heads/main")
        with self.assertRaises(consumer_config.ConfigError):
            policy.check_resolved_ref("refs/heads/release")
        with self.assertRaises(consumer_config.ConfigError):
            policy.check_resolved_ref("default")


if __name__ == "__main__":
    unittest.main(verbosity=2)
