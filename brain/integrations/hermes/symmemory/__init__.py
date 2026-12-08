"""Local Symaira Memory provider for Hermes.

Uses a local Symaira Memory CLI as a profile-wide semantic memory backend. It
deliberately stores only explicit durable facts (provider tool calls and
built-in-memory additions); it never bulk-ingests raw chat turns.

Writes arrive from two contexts: the person's own session (``primary``) and,
once Hermes forwards them, the background review that maintains memory after a
turn (``background_review``). A review write carries a provenance marker instead
of a flag the store would later confuse with a foreground fact; the review's
harness prompt is never stored, because only the written entry is mirrored and
raw turns are never harvested.

Backend: ``SYMAIRA_MEMORY_COMMAND`` (for example ``symaira agents memory``)
selects the CLI explicitly. Without it the provider keeps using an installed
``symmemory`` so an existing store stays in place, and otherwise falls back to
the Rust CLI (``symaira agents memory``, then ``symbrain memory``). Moving from
the legacy store to the Rust store is a separate, explicit step.
"""
from __future__ import annotations

import json
import os
import re
import shlex
import shutil
import subprocess
from typing import Any, Dict, List

from agent.memory_provider import MemoryProvider
from tools.registry import tool_error

# Secret detection: refuse credential values, not the words. A keyword needs an
# explicit ":" or "=" and a value of at least 12 characters from at least two
# character classes; Bearer needs a long token; provider prefixes and private
# key blocks are refused anywhere.
_ASSIGNMENT_RE = re.compile(
    r"(?i)\b(?:password|passphrase|passwd|pwd|api[_ -]?key|api[_ -]?token|access[_ -]?token"
    r"|auth[_ -]?token|client[_ -]?secret|secret|token)\b\s*[:=]\s*['\"]?([^\s'\"]+)"
)
_BEARER_RE = re.compile(r"(?i)\bbearer\s+([A-Za-z0-9._~+/=-]{20,})")
_PREFIX_RE = re.compile(
    r"-----BEGIN\s+(?:[A-Z ]+)?PRIVATE\s+KEY-----"
    r"|\bxkeysib-[A-Za-z0-9-]{20,}"
    r"|\bsk-(?:proj-|ant-)?[A-Za-z0-9_-]{20,}"
    r"|\bsk_live_[A-Za-z0-9]{16,}"
    r"|\bgh[pousr]_[A-Za-z0-9]{30,}"
    r"|\bgithub_pat_[A-Za-z0-9_]{20,}"
    r"|\bglpat-[A-Za-z0-9_-]{20}"
    r"|\bxox[baprs]-[A-Za-z0-9-]{10,}"
    r"|\b(?:AKIA|ASIA)[0-9A-Z]{16}\b"
    r"|\bAIza[0-9A-Za-z_-]{35}"
)
_MIN_SECRET_CHARS = 12
_MAX_FACT_CHARS = 800
_TIMEOUT_SECONDS = 8

# Agent contexts whose writes reach this provider: the person's own session and
# the automatic background review. Anything else (subagent, cron, flush) is a
# scratch context whose writes must not become standing facts.
WRITE_CONTEXTS = frozenset({"primary", "background_review"})
# ``metadata["write_origin"]`` of a background-review write (Hermes
# ``build_memory_write_metadata``). Mirrored entries carry it as provenance.
BACKGROUND_REVIEW_ORIGIN = "background_review"

RECALL_SCHEMA = {
    "name": "symmemory_recall",
    "description": "Search the local Symaira Memory store for durable prior preferences, decisions, and project context. Use at the start of a task or before a decision that may have prior context.",
    "parameters": {
        "type": "object",
        "properties": {
            "query": {"type": "string", "description": "Natural-language search query."},
            "limit": {"type": "integer", "description": "Maximum results (default 5, maximum 10)."},
        },
        "required": ["query"],
    },
}

REMEMBER_SCHEMA = {
    "name": "symmemory_remember",
    "description": "Store one concise, durable fact in local Symaira Memory. Use only for stable preferences, constraints, decisions, or environment facts. Never store passwords, tokens, keys, private keys, raw logs, or temporary task state.",
    "parameters": {
        "type": "object",
        "properties": {
            "content": {"type": "string", "description": "Concise objective fact."},
            "kind": {"type": "string", "enum": ["user", "feedback", "project", "reference"], "description": "Semantic category."},
            "scope": {"type": "string", "enum": ["global", "project", "agent", "user", "session"], "description": "Default global; project for repository-specific facts."},
            "entities": {"type": "string", "description": "Optional comma-separated entities."},
        },
        "required": ["content", "kind"],
    },
}


def _looks_secret(value: str) -> bool:
    if len(value) < _MIN_SECRET_CHARS:
        return False
    classes = (
        any(c.islower() for c in value),
        any(c.isupper() for c in value),
        any(c.isdigit() for c in value),
        any(not c.isalnum() for c in value),
    )
    return sum(classes) >= 2


def contains_secret(text: str) -> bool:
    """True when ``text`` carries a credential value rather than just the word."""
    if _PREFIX_RE.search(text) or _BEARER_RE.search(text):
        return True
    return any(_looks_secret(match.group(1)) for match in _ASSIGNMENT_RE.finditer(text))


def resolve_command(environ: Dict[str, str] | None = None, which=shutil.which) -> List[str]:
    """The memory CLI argv prefix, or ``[]`` when no backend is installed."""
    env = os.environ if environ is None else environ
    override = env.get("SYMAIRA_MEMORY_COMMAND", "").strip()
    if override:
        return shlex.split(override)
    for binary, prefix in (("symmemory", []), ("symaira", ["agents", "memory"]), ("symbrain", ["memory"])):
        path = which(binary)
        if path:
            return [path, *prefix]
    return []


class SymmemoryMemoryProvider(MemoryProvider):
    """Hermes external-memory provider backed by a local Symaira Memory CLI."""

    def __init__(self, command: List[str] | None = None) -> None:
        self._command = resolve_command() if command is None else command
        self._session_id = ""
        self._agent_context = "primary"
        self._write_enabled = True

    @property
    def name(self) -> str:
        return "symmemory"

    def is_available(self) -> bool:
        return bool(self._command)

    def initialize(self, session_id: str, **kwargs: Any) -> None:
        self._session_id = session_id
        self._agent_context = str(kwargs.get("agent_context") or "primary")
        self._write_enabled = self._agent_context in WRITE_CONTEXTS

    def system_prompt_block(self) -> str:
        return (
            "# Symaira Memory\n"
            "Active local semantic memory provider. Before decisions or when prior context may matter, use symmemory_recall. "
            "Store only concise, durable facts with symmemory_remember; never store credentials, tokens, private keys, raw logs, or temporary task state."
        )

    def prefetch(self, query: str, *, session_id: str = "") -> str:
        records = self._search(query, limit=5)
        safe = [item for item in (self._content(record) for record in records) if item]
        if not safe:
            return ""
        return "## Symaira Memory recall\n" + "\n".join(f"- {item}" for item in safe[:5])

    def sync_turn(self, user_content: str, assistant_content: str, *, session_id: str = "", messages: List[Dict[str, Any]] | None = None, **kwargs: Any) -> None:
        # Raw conversations are intentionally not harvested: explicit facts are
        # safer, auditable, and avoid filling the store with conversational noise.
        return None

    def get_tool_schemas(self) -> List[Dict[str, Any]]:
        return [RECALL_SCHEMA, REMEMBER_SCHEMA]

    def handle_tool_call(self, tool_name: str, args: Dict[str, Any], **kwargs: Any) -> str:
        if tool_name == "symmemory_recall":
            query = str(args.get("query", "")).strip()
            if not query:
                return tool_error("query is required")
            try:
                limit = max(1, min(int(args.get("limit", 5)), 10))
            except (TypeError, ValueError):
                return tool_error("limit must be an integer")
            results = [item for item in (self._content(record) for record in self._search(query, limit)) if item]
            return json.dumps({"results": results, "count": len(results)})
        if tool_name == "symmemory_remember":
            content = str(args.get("content", "")).strip()
            if not content:
                return tool_error("content is required")
            if contains_secret(content):
                return tool_error("Refused: credentials and secrets must not be stored in Symaira Memory")
            if not self._allows_write():
                return tool_error("Writes are disabled outside the primary agent context")
            cmd = self._set_command(
                content,
                str(args.get("kind", "reference")),
                str(args.get("scope", "global")),
                BACKGROUND_REVIEW_ORIGIN if self._agent_context == BACKGROUND_REVIEW_ORIGIN else "",
            )
            entities = str(args.get("entities", "")).strip()
            if entities:
                cmd.extend(["--entities", entities])
            ok, detail = self._run(cmd)
            return json.dumps({"stored": ok, "detail": detail})
        return tool_error(f"Unknown tool: {tool_name}")

    def on_memory_write(self, action: str, target: str, content: str, metadata: Dict[str, Any] | None = None) -> None:
        """Mirror a built-in memory write: ``add``, ``replace`` and ``remove``.

        ``replace``/``remove`` are identified by ``metadata["previous_content"]``,
        the entry the store reports it removed. Without that identity a mirrored
        update cannot be applied — deleting by ``old_text`` alone would delete
        the wrong entry, and writing the new text would leave a stale duplicate —
        so the write is skipped rather than guessed.

        Only the memory entry itself reaches this method: the review harness
        prompt is never part of a write, and raw turns are never harvested
        (``sync_turn`` is a no-op).
        """
        if action not in ("add", "replace", "remove") or not self._allows_write(metadata):
            return
        origin = self._origin(metadata)
        content = " ".join(str(content or "").split())
        if action != "remove" and (not content or contains_secret(content)):
            return
        if action in ("replace", "remove"):
            previous = " ".join(str((metadata or {}).get("previous_content") or "").split())
            if not previous:
                return
            self._forget(previous)
            if action == "remove":
                return
        kind = "reference" if origin else ("user" if target == "user" else "reference")
        self._run(self._set_command(content, kind, "global", origin))

    def _allows_write(self, metadata: Dict[str, Any] | None = None) -> bool:
        """Whether a write may be mirrored from this context.

        A secondary context is normally read-only, but the background review is
        exactly where a post-turn fact is written. Its writes name themselves in
        ``metadata["write_origin"]``, which the harness builds — not the model.
        """
        if self._write_enabled:
            return True
        return self._origin(metadata) == BACKGROUND_REVIEW_ORIGIN

    @staticmethod
    def _origin(metadata: Dict[str, Any] | None) -> str:
        """``background_review`` provenance of a write, or ``""``."""
        origin = str((metadata or {}).get("write_origin") or "").strip()
        return BACKGROUND_REVIEW_ORIGIN if origin == BACKGROUND_REVIEW_ORIGIN else ""

    def _forget(self, previous: str) -> None:
        """Deletes stored entries whose content is exactly ``previous``."""
        wanted = " ".join(previous.split())
        if not wanted:
            return
        for record in self._search(wanted, limit=10):
            memory = record.get("memory", record) if isinstance(record, dict) else None
            if not isinstance(memory, dict):
                continue
            if " ".join(str(memory.get("content", "")).split()) != wanted:
                continue
            memory_id = str(memory.get("id") or "").strip()
            if memory_id:
                self._run([*self._command, "delete", memory_id])

    def _set_command(self, content: str, kind: str, scope: str, origin: str = "") -> List[str]:
        cmd = [*self._command, "set", content[:_MAX_FACT_CHARS], "--kind", kind, "--scope", scope]
        if self._session_id:
            cmd.extend(["--session", self._session_id])
        if origin:
            # Provenance, not a behavior switch: the entry stays in the normal
            # store and retrieval, but a reader can tell a review write apart.
            cmd.extend([
                "--author", f"hermes:{origin}",
                "--metadata", json.dumps({"write_origin": origin}, sort_keys=True),
            ])
        return cmd

    def _search(self, query: str, limit: int) -> List[Dict[str, Any]]:
        ok, output = self._run([*self._command, "search", query, "--output", "json", "--limit", str(limit)])
        if not ok:
            return []
        try:
            parsed = json.loads(output)
        except json.JSONDecodeError:
            return []
        if isinstance(parsed, dict):
            parsed = parsed.get("results", [])
        return parsed if isinstance(parsed, list) else []

    @staticmethod
    def _content(record: Any) -> str:
        if not isinstance(record, dict):
            return ""
        memory = record.get("memory", record)
        if not isinstance(memory, dict):
            return ""
        content = str(memory.get("content", "")).strip()
        if not content or contains_secret(content):
            return ""
        return " ".join(content.split())[:_MAX_FACT_CHARS]

    def _run(self, cmd: List[str]) -> tuple[bool, str]:
        if not self._command:
            return False, "symmemory unavailable"
        try:
            completed = subprocess.run(cmd, text=True, capture_output=True, timeout=_TIMEOUT_SECONDS, check=False)
        except (OSError, subprocess.TimeoutExpired):
            return False, "symmemory unavailable"
        if completed.returncode != 0:
            return False, "symmemory command failed"
        return True, completed.stdout.strip()


def register(ctx: Any) -> None:
    ctx.register_memory_provider(SymmemoryMemoryProvider())
