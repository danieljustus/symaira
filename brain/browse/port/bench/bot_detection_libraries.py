#!/usr/bin/env python3
"""Pinned, run-time-fetched third-party bot-detection libraries.

BotD and CreepJS are MIT licensed, but neither is vendored here: the harness
downloads the exact pinned bytes into a local cache, verifies the sha256 from
``port/fixtures/bot-detection/libraries.json`` and refuses to use a file that
does not match. That keeps third-party code out of the Apache-2.0 tree while
keeping a run reproducible and byte-identifiable.

Both are optional. When a library cannot be fetched or verified, the report
records ``unavailable`` or ``pin_mismatch`` and the run continues with the
first-party probe from :mod:`bot_probe_page`.
"""
from __future__ import annotations

import hashlib
import json
import re
import shutil
import ssl
import subprocess
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

PINS_FILE_NAME = "libraries.json"
HEX64 = re.compile(r"^[0-9a-f]{64}$")
USER_AGENT = "symbrowse-bot-detection-harness/1"

# CreepJS prints its verdict as free text. These are the three headless ratios
# of the `headless-resistance-detection` block.
CREEPJS_RATIOS = {
    "like_headless_percent": re.compile(r"(\d+(?:\.\d+)?)%\s+like headless"),
    "headless_percent": re.compile(r"(\d+(?:\.\d+)?)%\s+headless"),
    "stealth_percent": re.compile(r"(\d+(?:\.\d+)?)%\s+stealth"),
}


class LibraryUnavailable(Exception):
    """A library is missing, offline or pinned to different bytes."""


def default_pins_path(harness_dir: Path | None = None) -> Path:
    base = harness_dir or Path(__file__).resolve().parent
    return base.parent / "fixtures" / "bot-detection" / PINS_FILE_NAME


def load_pins(path: Path | None = None) -> dict[str, Any]:
    """Load and validate the pin manifest.

    Validation is strict on purpose: a pin without a sha256 is not a pin.
    """
    pins_path = path or default_pins_path()
    document = json.loads(pins_path.read_text(encoding="utf-8"))
    libraries = document.get("libraries")
    if not isinstance(libraries, dict) or not libraries:
        raise ValueError(f"{pins_path}: no libraries pinned")
    for name, entry in libraries.items():
        if not entry.get("license"):
            raise ValueError(f"{pins_path}: {name} has no recorded license")
        artifacts = entry.get("artifacts") or ([entry["artifact"]] if entry.get("artifact") else [])
        if not artifacts:
            raise ValueError(f"{pins_path}: {name} has no artifact")
        for artifact in artifacts:
            if not artifact.get("url"):
                raise ValueError(f"{pins_path}: {name} artifact without url")
            if not HEX64.match(str(artifact.get("sha256", ""))):
                raise ValueError(f"{pins_path}: {name} artifact has no sha256 pin")
    return document


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _download(url: str, timeout: float) -> bytes:
    """Fetch one pinned artifact.

    Integrity comes from the sha256 pin, not from the transport, so the macOS
    system `curl` is an acceptable fallback when the interpreter ships without
    a CA bundle (the Python.org framework build on this host does).
    """
    request = urllib.request.Request(url, headers={"user-agent": USER_AGENT})
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:  # noqa: S310 - pinned https URL
            return response.read()
    except ssl.SSLError as error:
        return _download_with_curl(url, timeout, error)
    except (urllib.error.URLError, OSError) as error:
        reason = getattr(error, "reason", error)
        if isinstance(reason, ssl.SSLError):
            return _download_with_curl(url, timeout, reason)
        raise LibraryUnavailable(f"fetch {url}: {type(error).__name__}: {error}") from error


def _download_with_curl(url: str, timeout: float, cause: Exception) -> bytes:
    curl = shutil.which("curl")
    if curl is None:
        raise LibraryUnavailable(f"fetch {url}: TLS verification failed and curl is unavailable: {cause}")
    completed = subprocess.run(
        [curl, "--fail", "--location", "--silent", "--show-error",
         "--max-time", str(int(timeout)), "--user-agent", USER_AGENT, url],
        capture_output=True, timeout=timeout + 10,
    )
    if completed.returncode != 0:
        raise LibraryUnavailable(
            f"fetch {url}: curl exited {completed.returncode}: "
            + completed.stderr.decode("utf-8", "replace")[:200]
        )
    return completed.stdout


def fetch_verified(url: str, expected_sha256: str, cache_dir: Path, timeout: float = 30.0) -> Path:
    """Return a cached file whose bytes match ``expected_sha256``.

    A cache hit still gets verified, and a downloaded file is only written after
    verification, so a corrupted or substituted artifact never reaches an engine.
    """
    if not HEX64.match(expected_sha256):
        raise LibraryUnavailable(f"invalid sha256 pin for {url}")
    cache_dir.mkdir(parents=True, exist_ok=True)
    name = url.rsplit("/", 1)[-1]
    target = cache_dir / f"{expected_sha256[:12]}-{name}"
    if target.is_file():
        if sha256_bytes(target.read_bytes()) == expected_sha256:
            return target
        target.unlink()
    data = _download(url, timeout)
    actual = sha256_bytes(data)
    if actual != expected_sha256:
        raise LibraryUnavailable(
            f"pin mismatch for {url}: expected {expected_sha256}, got {actual}"
        )
    target.write_bytes(data)
    return target


def botd_bundle(pins: dict[str, Any], cache_dir: Path, timeout: float = 30.0) -> dict[str, Any]:
    """Fetch and verify the pinned BotD ESM bundle."""
    entry = pins["libraries"]["botd"]
    artifact = entry["artifact"]
    path = fetch_verified(artifact["url"], artifact["sha256"], cache_dir, timeout)
    return {
        "status": "ready",
        "version": entry["version"],
        "license": entry["license"],
        "url": artifact["url"],
        "sha256": artifact["sha256"],
        "path": path,
    }


def render_botd_page(pins: dict[str, Any]) -> str:
    """BotD page. Loaded from the loopback server, never from a third-party CDN."""
    version = pins["libraries"]["botd"]["version"]
    script = """
import { collect, detect, detectors, sources } from "/lib/botd.esm.js";
const payload = { library: "botd", version: "__VERSION__", ok: false, error: null,
                  result: null, detections: null, components: null };
const bounded = (value, limit) => {
  const encoded = JSON.stringify(value);
  return encoded.length > limit ? { truncated: encoded.slice(0, limit) } : JSON.parse(encoded);
};
try {
  const components = await collect(sources);
  const [detections, final] = detect(components, detectors);
  payload.result = final;
  payload.detections = detections;
  // Component states make a verdict auditable: a `botKind` alone does not say
  // which detector fired or on what value.
  payload.components = bounded(components, 8000);
  payload.ok = true;
} catch (error) {
  payload.error = String((error && error.stack) || error);
}
try {
  await fetch("/collect/botd", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(payload),
  });
} catch (error) {
  document.title = "collect-failed: " + String(error);
}
""".replace("__VERSION__", version)
    return (
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">"
        "<title>symbrowse bot-detection BotD</title></head><body>"
        "<main><h1>BotD</h1><p>Runs the pinned BotD bundle against this engine.</p></main>"
        "<script type=\"module\">" + script + "</script></body></html>"
    )


def verify_creepjs(pins: dict[str, Any], cache_dir: Path, timeout: float = 30.0) -> dict[str, Any]:
    """Verify both pinned CreepJS artifacts before trusting its page verdict."""
    entry = pins["libraries"]["creepjs"]
    verified: list[dict[str, Any]] = []
    for artifact in entry["artifacts"]:
        path = fetch_verified(artifact["url"], artifact["sha256"], cache_dir, timeout)
        verified.append({"url": artifact["url"], "sha256": artifact["sha256"], "bytes": path.stat().st_size})
    return {
        "status": "verified",
        "version": entry["version"],
        "license": entry["license"],
        "page_url": entry["page"]["url"],
        "artifacts": verified,
    }


def creepjs_extract_expression(limit: int = 4000) -> str:
    """Expression that returns CreepJS' rendered verdict text as JSON."""
    return (
        "JSON.stringify({title: document.title, url: location.href, "
        "text: (document.body ? document.body.innerText : '').slice(0, "
        + str(int(limit))
        + ")})"
    )


def parse_creepjs_report(text: str) -> dict[str, Any]:
    """Extract the headless ratios CreepJS renders, plus a bounded text excerpt."""
    ratios: dict[str, float] = {}
    for key, pattern in CREEPJS_RATIOS.items():
        match = pattern.search(text)
        if match:
            ratios[key] = float(match.group(1))
    verdict = "unknown"
    if ratios:
        # CreepJS prints 0% for every ratio on a browser it cannot flag.
        flagged = any(value > 0 for value in ratios.values())
        verdict = "leak" if flagged else "clean"
    return {"ratios": ratios, "verdict": verdict, "excerpt": text[:1200]}
