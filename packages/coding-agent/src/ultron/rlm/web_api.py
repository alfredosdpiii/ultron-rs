"""`web`: native provider web search and URL fetch routed through the Rust host.

Uses the active provider's native search backend when available (Claude Code CLI `WebSearch`/`WebFetch`,
OpenAI Codex Responses `web_search`, Antigravity `search_web`, Anthropic `web_search_20250305`, OpenAI/xAI
Responses `web_search`, Google Gemini `google_search`, ZAI MCP `web_search_prime`), falling back cleanly
to DuckDuckGo HTML search and built-in HTTP text fetch otherwise.

    results = await web.search("rust 1.88 release notes")
    page = await web.fetch("https://doc.rust-lang.org/std/")
    info = await web.status()
"""

from __future__ import annotations

from typing import Any


class WebResult(str):
    """Text returned by `web.search` / `web.fetch`, with `.backend`, `.truncated`, and `.native_error`."""

    backend: str
    truncated: bool
    native_error: str | None

    def __new__(
        cls,
        text: str,
        *,
        backend: str = "",
        truncated: bool = False,
        native_error: str | None = None,
    ) -> "WebResult":
        obj = super().__new__(cls, text)
        obj.backend = backend
        obj.truncated = truncated
        obj.native_error = native_error
        return obj


class Web:
    """Native web search and URL fetch routed via the active Ultron provider."""

    def __init__(self, bridge: Any) -> None:
        self._bridge = bridge

    async def search(
        self,
        query: str,
        *,
        max_results: int = 8,
        backend: str | None = None,
    ) -> WebResult:
        """Search the web via the active provider's native backend (or DuckDuckGo fallback).

        `backend` may be None/"auto" (native with DDG fallback), "native" (native only), or "ddg".
        """
        if not isinstance(query, str) or not query.strip():
            raise ValueError("web.search query must be a non-empty string")
        payload: dict[str, Any] = {"query": query.strip(), "max_results": int(max_results)}
        if backend is not None:
            payload["backend"] = str(backend)
        data = await self._bridge.request("web.search", payload)
        return WebResult(
            str(data.get("text", "")),
            backend=str(data.get("backend", "")),
            native_error=data.get("nativeError"),
        )

    async def fetch(self, url: str, *, backend: str | None = None) -> WebResult:
        """Fetch a URL's text content via native fetch (Claude Code WebFetch) or built-in HTTP."""
        if not isinstance(url, str) or not url.strip():
            raise ValueError("web.fetch url must be a non-empty string")
        payload: dict[str, Any] = {"url": url.strip()}
        if backend is not None:
            payload["backend"] = str(backend)
        data = await self._bridge.request("web.fetch", payload)
        return WebResult(
            str(data.get("text", "")),
            backend=str(data.get("backend", "")),
            truncated=bool(data.get("truncated", False)),
            native_error=data.get("nativeError"),
        )

    async def status(self) -> dict[str, Any]:
        """Return active provider, native search/fetch availability, and current search config."""
        return await self._bridge.request("web.status", {})

    def __repr__(self) -> str:
        return "<web: search(query), fetch(url), status()>"
