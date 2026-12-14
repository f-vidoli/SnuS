"""Python client module for the SnuS HTTP API.

Zero-dependency client (uses stdlib urllib) supporting Bearer token auth and
`/whoami` account hash scoping via the `X-Account-Hash` header.

Example:
    from snus_api import SnusClient

    client = SnusClient("http://127.0.0.1:8080", account_hash="your_whoami_hash")
    print(client.health())
    print(client.list_modules())
    reply = client.run_command("py_test", "ping", ["dev"])
    print(reply.text, reply.data)
"""

from __future__ import annotations

from dataclasses import dataclass
import json
import os
from typing import Any, Optional
import urllib.error
import urllib.parse
import urllib.request


class SnusApiError(RuntimeError):
    """Raised when the SnuS API returns an HTTP or RFC 7807 problem error."""

    def __init__(self, status: int, title: str, detail: str) -> None:
        self.status = status
        self.title = title
        self.detail = detail
        super().__init__(f"HTTP {status} ({title}): {detail}")


@dataclass
class CommandInfo:
    name: str
    description: str
    usage: str


@dataclass
class ModuleInfo:
    name: str
    kind: str
    commands: list[CommandInfo]
    has_notification_renderer: bool


@dataclass
class CommandReply:
    ok: bool
    text: str
    data: Any = None


@dataclass
class Entry:
    key: str
    value: Any


@dataclass
class EntryPage:
    data: list[Entry]
    offset: int
    limit: int
    total: int


class SnusClient:
    """Synchronous HTTP client for the SnuS API."""

    def __init__(
        self,
        base_url: str = "http://127.0.0.1:8080",
        token: Optional[str] = None,
        account_hash: Optional[str] = None,
        timeout: float = 15.0,
    ) -> None:
        self.base_url = base_url.rstrip("/")
        self.token = token.strip() if token and token.strip() else None
        self.account_hash = (
            account_hash.strip() if account_hash and account_hash.strip() else None
        )
        self.timeout = float(timeout)

    @classmethod
    def from_env(
        cls,
        base_url: Optional[str] = None,
        token: Optional[str] = None,
        account_hash: Optional[str] = None,
        timeout: float = 15.0,
    ) -> "SnusClient":
        return cls(
            base_url=base_url or os.environ.get("SNUS_API_URL") or "http://127.0.0.1:8080",
            token=token if token is not None else os.environ.get("SNUS_API_TOKEN"),
            account_hash=(
                account_hash
                if account_hash is not None
                else os.environ.get("SNUS_ACCOUNT_HASH")
            ),
            timeout=timeout,
        )

    def _effective_account(self, account_hash: Optional[str]) -> Optional[str]:
        if account_hash is not None:
            stripped = account_hash.strip()
            return stripped if stripped else None
        return self.account_hash

    def _private_key(self, base_key: str, account_hash: Optional[str]) -> str:
        account = self._effective_account(account_hash)
        if not account:
            raise ValueError("account_hash is required for private entries")
        return f"{base_key}@{account}"

    def _request(
        self,
        method: str,
        path: str,
        *,
        query: Optional[dict[str, Any]] = None,
        body: Any = None,
        account_hash: Optional[str] = None,
        allow_command_error: bool = False,
    ) -> Any:
        url = f"{self.base_url}{path}"
        if query:
            filtered = {k: v for k, v in query.items() if v is not None}
            if filtered:
                url = f"{url}?{urllib.parse.urlencode(filtered)}"

        headers: dict[str, str] = {"Accept": "application/json"}
        if self.token:
            headers["Authorization"] = f"Bearer {self.token}"
        effective_account = self._effective_account(account_hash)
        if effective_account:
            headers["X-Account-Hash"] = effective_account

        data: Optional[bytes] = None
        if body is not None:
            headers["Content-Type"] = "application/json"
            data = json.dumps(body).encode("utf-8")

        req = urllib.request.Request(url, data=data, headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=self.timeout) as resp:
                raw = resp.read().decode("utf-8")
                return json.loads(raw) if raw else None
        except urllib.error.HTTPError as err:
            raw = err.read().decode("utf-8", errors="replace")
            try:
                payload = json.loads(raw) if raw else {}
            except json.JSONDecodeError:
                payload = {}

            if (
                allow_command_error
                and isinstance(payload, dict)
                and "ok" in payload
                and "text" in payload
            ):
                return payload

            title = (
                payload.get("title")
                if isinstance(payload, dict) and payload.get("title")
                else (err.reason or "Request failed")
            )
            detail = (
                payload.get("detail")
                if isinstance(payload, dict) and payload.get("detail")
                else (raw or str(err))
            )
            raise SnusApiError(err.code, str(title), str(detail)) from err

    def health(self) -> dict[str, Any]:
        return dict(self._request("GET", "/health"))

    def list_modules(self) -> list[ModuleInfo]:
        raw = self._request("GET", "/v1/modules")
        modules: list[ModuleInfo] = []
        for item in raw:
            commands = [
                CommandInfo(
                    name=str(c["name"]),
                    description=str(c.get("description", "")),
                    usage=str(c.get("usage", "")),
                )
                for c in item.get("commands", [])
            ]
            modules.append(
                ModuleInfo(
                    name=str(item["name"]),
                    kind=str(item["kind"]),
                    commands=commands,
                    has_notification_renderer=bool(
                        item.get("has_notification_renderer", False)
                    ),
                )
            )
        return modules

    def run_command(
        self,
        module: str,
        command: str,
        args: Optional[list[str]] = None,
        account_hash: Optional[str] = None,
    ) -> CommandReply:
        mod_seg = urllib.parse.quote(module, safe="")
        cmd_seg = urllib.parse.quote(command, safe="")
        effective = self._effective_account(account_hash)
        body: dict[str, Any] = {"args": [str(a) for a in (args or [])]}
        if effective:
            body["account_hash"] = effective
        raw = self._request(
            "POST",
            f"/v1/modules/{mod_seg}/commands/{cmd_seg}",
            body=body,
            account_hash=effective,
            allow_command_error=True,
        )
        return CommandReply(
            ok=bool(raw.get("ok", False)),
            text=str(raw.get("text", "")),
            data=raw.get("data"),
        )

    def list_entries(
        self,
        prefix: Optional[str] = None,
        offset: int = 0,
        limit: int = 200,
        account_hash: Optional[str] = None,
    ) -> EntryPage:
        raw = self._request(
            "GET",
            "/v1/entries",
            query={"prefix": prefix, "offset": offset, "limit": limit},
            account_hash=account_hash,
        )
        entries = [Entry(key=str(e["key"]), value=e.get("value")) for e in raw["data"]]
        return EntryPage(
            data=entries,
            offset=int(raw["offset"]),
            limit=int(raw["limit"]),
            total=int(raw["total"]),
        )

    def get_entry(self, key: str, account_hash: Optional[str] = None) -> Any:
        key_seg = urllib.parse.quote(key, safe="@.")
        return self._request(
            "GET",
            f"/v1/entries/{key_seg}",
            account_hash=account_hash,
        )

    def set_entry(
        self,
        key: str,
        value: Any,
        source: Optional[str] = None,
        account_hash: Optional[str] = None,
    ) -> CommandReply:
        key_seg = urllib.parse.quote(key, safe="@.")
        body: dict[str, Any] = {"value": value}
        if source is not None:
            body["source"] = source
        raw = self._request(
            "PUT",
            f"/v1/entries/{key_seg}",
            body=body,
            account_hash=account_hash,
        )
        return CommandReply(
            ok=bool(raw.get("ok", False)),
            text=str(raw.get("text", "")),
            data=raw.get("data"),
        )

    def get_private_entry(
        self, base_key: str, account_hash: Optional[str] = None
    ) -> Any:
        key = self._private_key(base_key, account_hash)
        return self.get_entry(key, account_hash=account_hash)

    def set_private_entry(
        self,
        base_key: str,
        value: Any,
        source: Optional[str] = None,
        account_hash: Optional[str] = None,
    ) -> CommandReply:
        key = self._private_key(base_key, account_hash)
        return self.set_entry(key, value, source=source, account_hash=account_hash)

    def subscriptions(
        self, account_hash: Optional[str] = None, prefix: str = "subscriptions."
    ) -> dict[str, bool]:
        account = self._effective_account(account_hash)
        if not account:
            raise ValueError("account_hash is required to query subscriptions")
        page = self.list_entries(prefix=prefix, account_hash=account)
        out: dict[str, bool] = {}
        suffix = f"@{account}"
        for entry in page.data:
            if entry.key.startswith(prefix) and entry.key.endswith(suffix):
                module = entry.key[len(prefix) : -len(suffix)]
                if module:
                    out[module] = bool(entry.value)
        return out
