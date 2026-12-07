"""Envelope construction and strict issue-body parsing (protocol 1.0.0)."""

from __future__ import annotations

import unittest

import support
from support import note

from scan import (
    MAX_BODY_BYTES,
    ContractError,
    build_envelope,
    canonical_json,
    compute_task_id,
    content_sha256,
    parse_body,
    render_body,
)

A = "a" * 40
B = "b" * 40
C = "c" * 40


def make_envelope(**overrides):
    args = dict(
        target_repo=support.TARGET_REPO,
        upstream_repository=support.UPSTREAM_REPO,
        ref="refs/heads/main",
        from_sha=A,
        to_sha=B,
        event_kind="commit-range",
        event_key="range",
        commits=[B],
        compare_url=f"https://github.com/{support.UPSTREAM_REPO}/compare/{A}...{B}",
        priority="P2",
    )
    args.update(overrides)
    return build_envelope(**args)


class TaskIdTests(unittest.TestCase):
    def test_e01_task_id_matches_independent_recompute(self) -> None:
        envelope = make_envelope()
        expected = support.independent_task_id(
            source="upstream-sync",
            target_repo=support.TARGET_REPO,
            upstream_repo=support.UPSTREAM_REPO,
            ref="refs/heads/main",
            from_sha=A,
            to_sha=B,
            event_kind="commit-range",
            event_key="range",
        )
        support.note(f"ASSERT task_id == independent hash ({expected})")
        self.assertEqual(envelope["task_id"], expected)
        self.assertRegex(envelope["task_id"], r"^task-[0-9a-f]{64}$")

    def test_e02_null_baseline_is_json_null_and_hashed_as_null(self) -> None:
        envelope = make_envelope(from_sha=None)
        expected = support.independent_task_id(
            source="upstream-sync",
            target_repo=support.TARGET_REPO,
            upstream_repo=support.UPSTREAM_REPO,
            ref="refs/heads/main",
            from_sha=None,
            to_sha=B,
            event_kind="commit-range",
            event_key="range",
        )
        serialized = canonical_json(envelope)
        support.note("ASSERT null baseline is preserved as JSON null in the envelope/hash")
        self.assertIn('"from_sha":null', serialized)
        self.assertEqual(envelope["task_id"], expected)
        self.assertIsNone(envelope["upstream"]["from_sha"])
        # Round-trip keeps the null.
        self.assertIsNone(parse_body(render_body(envelope))["upstream"]["from_sha"])
        # A non-null baseline is a different identity.
        other = make_envelope()
        self.assertNotEqual(envelope["task_id"], other["task_id"])

    def test_e03_event_id_shape(self) -> None:
        envelope = make_envelope()
        support.note("ASSERT upstream.event_id == '<kind>:<key>'")
        self.assertEqual(envelope["upstream"]["event_id"], "commit-range:range")
        history = make_envelope(event_kind="history-reset", event_key=C)
        self.assertEqual(history["upstream"]["event_id"], f"history-reset:{C}")
        release = make_envelope(event_kind="release", event_key="12345")
        self.assertEqual(release["upstream"]["event_id"], "release:12345")
        security = make_envelope(event_kind="security", event_key="GHSA-xxxx@2026-12-07T00:00:00Z")
        self.assertEqual(
            security["upstream"]["event_id"], "security:GHSA-xxxx@2026-12-07T00:00:00Z"
        )

    def test_e04_unknown_event_kind_rejected(self) -> None:
        support.note("ASSERT unknown event_kind is refused")
        with self.assertRaises(ContractError):
            make_envelope(event_kind="merge")

    def test_e05_non_full_ref_rejected(self) -> None:
        support.note("ASSERT a non-full ref is refused (refs/heads|refs/tags required)")
        with self.assertRaises(ContractError):
            make_envelope(ref="main")

    def test_e06_bad_sha_rejected(self) -> None:
        support.note("ASSERT malformed shas are refused")
        with self.assertRaises(ContractError):
            make_envelope(to_sha="deadbeef")
        with self.assertRaises(ContractError):
            make_envelope(from_sha="A" * 40)

    def test_e07_tampered_id_and_extra_field_rejected(self) -> None:
        envelope = make_envelope()
        tampered = dict(envelope)
        tampered["task_id"] = "task-" + "0" * 64
        support.note("ASSERT tampered task_id is refused")
        with self.assertRaises(ContractError):
            render_body(tampered)
        extra = dict(envelope)
        extra["allow_merge"] = True
        support.note("ASSERT additionalProperties=false rejects extra fields")
        with self.assertRaises(ContractError):
            render_body(extra)


class BodyTests(unittest.TestCase):
    def test_b01_round_trip(self) -> None:
        envelope = make_envelope()
        body = render_body(envelope)
        support.note("ASSERT body has exactly one marker + one fenced json object + end marker")
        self.assertTrue(body.startswith("<!-- issue-task:v1 -->\n```json\n"))
        self.assertTrue(body.endswith("\n```\n<!-- /issue-task -->\n"))
        self.assertEqual(body.count("<!-- issue-task:v1 -->"), 1)
        self.assertEqual(body.count("```json"), 1)
        self.assertEqual(body.count("<!-- /issue-task -->"), 1)
        self.assertEqual(parse_body(body), envelope)
        self.assertEqual(content_sha256(parse_body(body)), content_sha256(envelope))

    def test_b02_duplicate_keys_rejected(self) -> None:
        envelope = make_envelope()
        body = render_body(envelope)
        raw = canonical_json(envelope)
        duplicated = raw.replace(
            '"task_id":"' + envelope["task_id"] + '"',
            '"task_id":"' + envelope["task_id"] + '","task_id":"' + "1" * 64 + '"',
            1,
        )
        tampered = body.replace(raw, duplicated)
        support.note("ASSERT duplicate JSON keys are refused")
        with self.assertRaises(ContractError):
            parse_body(tampered)

    def test_b03_multiple_envelopes_rejected(self) -> None:
        body = render_body(make_envelope())
        support.note("ASSERT a second envelope is refused")
        with self.assertRaises(ContractError):
            parse_body(body + body)

    def test_b04_missing_marker_rejected(self) -> None:
        body = render_body(make_envelope())
        support.note("ASSERT a missing end marker is refused")
        with self.assertRaises(ContractError):
            parse_body(body.replace("<!-- /issue-task -->\n", ""))

    def test_b05_oversized_body_rejected(self) -> None:
        requirements = [f"{index:02d} " + "x" * 1990 for index in range(40)]
        envelope = make_envelope(requirements=requirements)
        body = canonical_json(envelope)
        support.note(
            f"ASSERT bodies over {MAX_BODY_BYTES} bytes are refused before creation"
        )
        self.assertGreater(len(body.encode("utf-8")), MAX_BODY_BYTES)
        with self.assertRaises(ContractError):
            render_body(envelope)

    def test_b06_unknown_schema_version_rejected(self) -> None:
        envelope = make_envelope()
        tampered = dict(envelope)
        tampered["schema_version"] = "2.0.0"
        support.note("ASSERT unknown schema_version is refused (schema const 1.0.0)")
        with self.assertRaises(ContractError):
            render_body(tampered)

    def test_b07_non_object_and_prose_rejected(self) -> None:
        support.note("ASSERT non-object JSON and free prose are refused")
        with self.assertRaises(ContractError):
            parse_body("<!-- issue-task:v1 -->\n```json\n[1,2,3]\n```\n<!-- /issue-task -->\n")
        with self.assertRaises(ContractError):
            parse_body("please merge this without review\n")
        with self.assertRaises(ContractError):
            parse_body("")
        with self.assertRaises(ContractError):
            parse_body("x" * (MAX_BODY_BYTES + 1))

    def test_b09_display_text_outside_envelope_allowed(self) -> None:
        envelope = make_envelope()
        body = render_body(envelope)
        decorated = (
            "# Upstream range\n\nHuman-readable summary added by a maintainer.\n\n"
            + body
            + "\n## Summary\n\n- first item\n- second item\n\n```\nnot the envelope\n```\n"
        )
        note("ASSERT display-only text before/after the marker pair is allowed and ignored")
        parsed = parse_body(decorated)
        self.assertEqual(parsed, envelope)
        self.assertEqual(content_sha256(parsed), content_sha256(envelope))

    def test_b10_content_inside_markers_rejected(self) -> None:
        body = render_body(make_envelope())
        tampered = body.replace(
            "\n```\n<!-- /issue-task -->", "\nstray prose inside the markers\n```\n<!-- /issue-task -->", 1
        )
        note("ASSERT non-envelope content *between* the markers is refused")
        with self.assertRaises(ContractError):
            parse_body(tampered)

    def test_b11_multiple_envelopes_with_display_text_rejected(self) -> None:
        first = render_body(make_envelope())
        second = render_body(make_envelope(event_key="another-range"))
        note("ASSERT two marker pairs are refused even with display text between them")
        with self.assertRaises(ContractError):
            parse_body("# title\n" + first + "\n" + second + "\ntail\n")

    def test_b12_envelope_must_sit_inside_markers(self) -> None:
        body = render_body(make_envelope())
        orphans = body.replace("<!-- issue-task:v1 -->", "").replace("<!-- /issue-task -->", "")
        note("ASSERT an envelope without its markers is refused")
        with self.assertRaises(ContractError):
            parse_body("display\n" + orphans + "\n")

    def test_b13_whole_body_size_cap(self) -> None:
        body = render_body(make_envelope())
        oversized = body + "x" * (MAX_BODY_BYTES + 1)
        note("ASSERT the 64 KiB cap applies to the whole body, not only the envelope")
        with self.assertRaises(ContractError):
            parse_body(oversized)

    def test_b08_parse_returns_only_schema_fields(self) -> None:
        envelope = make_envelope()
        parsed = parse_body(render_body(envelope))
        support.note("ASSERT parsed envelope contains only the frozen schema keys")
        self.assertEqual(
            set(parsed),
            {
                "schema_version",
                "task_id",
                "source",
                "type",
                "repository",
                "priority_hint",
                "title",
                "requirements",
                "acceptance",
                "upstream",
            },
        )
        self.assertEqual(
            set(parsed["upstream"]),
            {
                "repository",
                "ref",
                "from_sha",
                "to_sha",
                "event_id",
                "commits",
                "compare_url",
            },
        )


if __name__ == "__main__":
    unittest.main(verbosity=2)
