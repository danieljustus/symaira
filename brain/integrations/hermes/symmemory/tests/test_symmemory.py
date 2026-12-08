"""Unit tests for the Hermes symmemory provider, runnable without Hermes.

Run: python3 -m unittest discover -s brain/integrations/hermes/symmemory/tests
"""
from __future__ import annotations

import importlib.util
import json
import sys
import tempfile
import types
import unittest
from pathlib import Path

PLUGIN = Path(__file__).resolve().parents[1] / "__init__.py"


def load_plugin():
    """Import the plugin with minimal stand-ins for the Hermes modules it uses."""
    agent = types.ModuleType("agent")
    memory_provider = types.ModuleType("agent.memory_provider")
    memory_provider.MemoryProvider = type("MemoryProvider", (), {})
    tools = types.ModuleType("tools")
    registry = types.ModuleType("tools.registry")
    registry.tool_error = lambda message: json.dumps({"error": message})
    sys.modules.update({
        "agent": agent,
        "agent.memory_provider": memory_provider,
        "tools": tools,
        "tools.registry": registry,
    })
    spec = importlib.util.spec_from_file_location("symmemory_plugin", PLUGIN)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


plugin = load_plugin()


class SecretFilterTests(unittest.TestCase):
    def test_prose_that_mentions_secret_words_passes(self):
        for text in (
            "TestFlight notes: email and password sign-in, macOS cloze crash fix",
            "BREVO_API_KEY is set as secret on the staging Worker",
            "Rotate the API key every 90 days",
            "token budget for the gateway is 50k",
        ):
            with self.subTest(text=text):
                self.assertFalse(plugin.contains_secret(text))

    def test_credential_values_are_refused(self):
        github = "gh" + "p_" + "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8"
        aws = "AK" + "IA" + "ABCDEFGHIJKLMNOP"
        brevo = "xkey" + "sib-" + "0123456789abcdef0123456789abcdef"
        for text in (
            "password: hunter2hunter2",
            'api_key = "Zx9-qwerty-12345"',
            "Authorization: Bearer " + "abcDEF123456ghiJKL789012",
            "deploy with " + github,
            "aws " + aws,
            "brevo " + brevo,
            "-----BEGIN OPENSSH " + "PRIVATE KEY-----",
        ):
            with self.subTest(text=text):
                self.assertTrue(plugin.contains_secret(text))

    def test_short_or_single_class_values_are_not_secrets(self):
        self.assertFalse(plugin.contains_secret("password: none"))
        self.assertFalse(plugin.contains_secret("secret: documentation"))


class BackendResolutionTests(unittest.TestCase):
    def test_override_wins(self):
        command = plugin.resolve_command({"SYMAIRA_MEMORY_COMMAND": "symaira agents memory"}, which=lambda _: None)
        self.assertEqual(command, ["symaira", "agents", "memory"])

    def test_installed_legacy_cli_is_kept_before_the_rust_cli(self):
        found = {"symmemory": "/bin/symmemory", "symaira": "/bin/symaira"}
        self.assertEqual(plugin.resolve_command({}, which=found.get), ["/bin/symmemory"])

    def test_rust_cli_is_the_fallback(self):
        self.assertEqual(
            plugin.resolve_command({}, which={"symaira": "/bin/symaira"}.get),
            ["/bin/symaira", "agents", "memory"],
        )
        self.assertEqual(
            plugin.resolve_command({}, which={"symbrain": "/bin/symbrain"}.get),
            ["/bin/symbrain", "memory"],
        )
        self.assertEqual(plugin.resolve_command({}, which=lambda _: None), [])


class ProviderTests(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.log = Path(self.dir.name) / "calls.jsonl"
        fake = Path(self.dir.name) / "fake_cli.py"
        fake.write_text(
            "import json, sys\n"
            f"open({str(self.log)!r}, 'a').write(json.dumps(sys.argv[1:]) + '\\n')\n"
            "if sys.argv[1] == 'search':\n"
            "    print(json.dumps([{'memory': {'content': 'Uses  the Rust store'}},"
            " {'memory': {'content': 'password: hunter2hunter2'}}]))\n"
        )
        self.provider = plugin.SymmemoryMemoryProvider([sys.executable, str(fake)])
        self.provider.initialize("sess-1")

    def tearDown(self):
        self.dir.cleanup()

    def calls(self):
        return [json.loads(line) for line in self.log.read_text().splitlines()]

    def test_recall_drops_secret_records_and_normalises_whitespace(self):
        out = json.loads(self.provider.handle_tool_call("symmemory_recall", {"query": "store", "limit": 3}))
        self.assertEqual(out, {"results": ["Uses the Rust store"], "count": 1})
        self.assertEqual(self.calls()[0], ["search", "store", "--output", "json", "--limit", "3"])

    def test_remember_passes_kind_scope_session_and_entities(self):
        out = json.loads(self.provider.handle_tool_call(
            "symmemory_remember",
            {"content": "Daniel prefers German replies", "kind": "user", "entities": "Daniel"},
        ))
        self.assertTrue(out["stored"])
        self.assertEqual(self.calls()[0], [
            "set", "Daniel prefers German replies", "--kind", "user", "--scope", "global",
            "--session", "sess-1", "--entities", "Daniel",
        ])

    def test_remember_refuses_secrets_and_secondary_contexts(self):
        refused = json.loads(self.provider.handle_tool_call(
            "symmemory_remember", {"content": "password: hunter2hunter2", "kind": "reference"}))
        self.assertIn("Refused", refused["error"])
        self.provider.initialize("sess-2", agent_context="subagent")
        blocked = json.loads(self.provider.handle_tool_call(
            "symmemory_remember", {"content": "harmless fact", "kind": "reference"}))
        self.assertIn("disabled", blocked["error"])
        self.assertFalse(self.log.exists())

    def test_without_a_backend_the_provider_is_unavailable(self):
        provider = plugin.SymmemoryMemoryProvider([])
        self.assertFalse(provider.is_available())
        self.assertEqual(provider.prefetch("anything"), "")


class MirrorTests(unittest.TestCase):
    """Built-in memory writes mirrored into the store, including the review path."""

    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.log = Path(self.dir.name) / "calls.jsonl"
        fake = Path(self.dir.name) / "fake_cli.py"
        fake.write_text(
            "import json, sys\n"
            f"open({str(self.log)!r}, 'a').write(json.dumps(sys.argv[1:]) + '\\n')\n"
            "if sys.argv[1] == 'search':\n"
            "    print(json.dumps(["
            "{'memory': {'id': 'm1', 'content': 'Prefers German replies'}},"
            " {'memory': {'id': 'm2', 'content': 'Prefers German replies now and then'}},"
            " {'memory': {'id': 'm3', 'content': 'Uses the Rust store'}}]))\n"
        )
        self.provider = plugin.SymmemoryMemoryProvider([sys.executable, str(fake)])

    def tearDown(self):
        self.dir.cleanup()

    def calls(self):
        if not self.log.exists():
            return []
        return [json.loads(line) for line in self.log.read_text().splitlines()]

    def initialize(self, context="background_review"):
        self.provider.initialize("sess-review", agent_context=context)

    def test_a_review_add_is_mirrored_with_its_provenance(self):
        self.initialize()
        self.provider.on_memory_write(
            "add", "memory", "Nightly harvest runs at 03:00 CET",
            {"write_origin": "background_review", "execution_context": "background_review"},
        )
        calls = self.calls()
        self.assertEqual(len(calls), 1)
        written = calls[0]
        self.assertEqual(written[0], "set")
        self.assertEqual(written[1], "Nightly harvest runs at 03:00 CET")
        self.assertEqual(written[2:6], ["--kind", "reference", "--scope", "global"])
        self.assertEqual(written[written.index("--author") + 1], "hermes:background_review")
        self.assertEqual(
            json.loads(written[written.index("--metadata") + 1]),
            {"write_origin": "background_review"},
        )

    def test_a_review_replace_deletes_the_named_entry_then_stores_the_edit(self):
        self.initialize()
        self.provider.on_memory_write(
            "replace", "memory", "Prefers German replies always",
            {"previous_content": "Prefers German replies", "write_origin": "background_review"},
        )
        calls = self.calls()
        self.assertEqual(calls[0][0], "search", "the entry is located by content")
        self.assertEqual(
            [call[:2] for call in calls[1:]],
            [["delete", "m1"], ["set", "Prefers German replies always"]],
            "only the exactly matching entry is deleted, then the edit is stored",
        )

    def test_a_review_remove_deletes_only_the_named_entry(self):
        self.initialize()
        self.provider.on_memory_write(
            "remove", "memory", "",
            {"previous_content": "Uses  the Rust store", "write_origin": "background_review"},
        )
        self.assertEqual(
            [call[:2] for call in self.calls()],
            [["search", "Uses the Rust store"], ["delete", "m3"]],
            "whitespace-normalized identity matches, and nothing is written back",
        )

    def test_a_replace_without_the_previous_entry_is_skipped(self):
        self.initialize()
        self.provider.on_memory_write(
            "replace", "memory", "Prefers German replies always",
            {"write_origin": "background_review"},
        )
        self.assertEqual(self.calls(), [], "no identity means no safe write")
        self.provider.on_memory_write("remove", "memory", "", {"write_origin": "background_review"})
        self.assertEqual(self.calls(), [])

    def test_a_secondary_context_stays_read_only_without_review_provenance(self):
        self.initialize("subagent")
        self.provider.on_memory_write(
            "add", "memory", "Harmless but out of context fact",
            {"write_origin": "assistant_tool", "execution_context": "foreground"},
        )
        self.assertEqual(self.calls(), [])

    def test_a_secondary_context_accepts_a_harness_marked_review_write(self):
        self.initialize("subagent")
        self.provider.on_memory_write(
            "add", "memory", "Fact written by the post-turn review",
            {"write_origin": "background_review"},
        )
        self.assertEqual(len(self.calls()), 1)

    def test_secrets_are_never_mirrored_from_the_review(self):
        self.initialize()
        self.provider.on_memory_write(
            "add", "memory", "password: hunter2hunter2", {"write_origin": "background_review"}
        )
        self.assertNotIn("set", [call[0] for call in self.calls()])

    def test_the_review_tool_path_also_carries_provenance(self):
        self.initialize()
        out = json.loads(self.provider.handle_tool_call(
            "symmemory_remember", {"content": "Vault paths use symvault://", "kind": "reference"}))
        self.assertTrue(out["stored"], out)
        written = self.calls()[0]
        self.assertEqual(written[written.index("--author") + 1], "hermes:background_review")

    def test_raw_turns_and_recall_never_write(self):
        self.initialize()
        self.provider.sync_turn("the review harness prompt", "a review answer")
        self.provider.prefetch("anything")
        self.assertNotIn("set", [call[0] for call in self.calls()])
        self.assertNotIn("delete", [call[0] for call in self.calls()])


if __name__ == "__main__":
    unittest.main()
