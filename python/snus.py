"""SnuS Python module SDK.

Provides the Module runtime, command/event decorators, and kernel/registry RPC helpers
for Python modules under inputs/<name>/ or outputs/<name>/.
"""

from __future__ import annotations

import asyncio
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
import inspect
import json
import os
import sys
import threading
from typing import Any, Callable, Optional


@dataclass
class CommandReply:
    ok: bool
    text: str
    data: Any = None

    def to_dict(self) -> dict[str, Any]:
        payload: dict[str, Any] = {"ok": bool(self.ok), "text": str(self.text)}
        if self.data is not None:
            payload["data"] = self.data
        return payload


def ok(text: str, data: Any = None) -> CommandReply:
    return CommandReply(ok=True, text=text, data=data)


def err(text: str) -> CommandReply:
    return CommandReply(ok=False, text=text)


@dataclass
class ChangeEvent:
    key: str
    old: Any
    new: Any
    source: str

    @classmethod
    def from_dict(cls, raw: dict[str, Any]) -> "ChangeEvent":
        return cls(
            key=str(raw.get("key", "")),
            old=raw.get("old"),
            new=raw.get("new"),
            source=str(raw.get("source", "")),
        )

    def to_dict(self) -> dict[str, Any]:
        return {
            "key": self.key,
            "old": self.old,
            "new": self.new,
            "source": self.source,
        }


@dataclass
class CommandContext:
    module_name: str
    command: str
    args: list[str]
    account_hash: Optional[str]
    config: dict[str, Any]
    module: "Module"

    def get(self, key: str) -> Any:
        return self.module.get(key)

    def set(self, key: str, value: Any, source: Optional[str] = None) -> Any:
        return self.module.set(key, value, source=source)

    def list_by_prefix(self, prefix: str = "") -> list[tuple[str, Any]]:
        return self.module.list_by_prefix(prefix)

    def list_keys(self, prefix: Optional[str] = None) -> list[str]:
        return self.module.list_keys(prefix=prefix)

    def dispatch_command(
        self,
        module: str,
        command: str,
        args: Optional[list[str]] = None,
        account_hash: Optional[str] = None,
    ) -> dict[str, Any]:
        return self.module.dispatch_command(
            module, command, args=args, account_hash=account_hash
        )


def _matches_pattern(pattern: str, key: str) -> bool:
    if pattern in ("", "*"):
        return True
    if pattern == key:
        return True
    if pattern.endswith("@*"):
        base = pattern[:-2]
        return key.startswith(f"{base}@")
    return False


def _invoke_callable(fn: Callable[..., Any], *args: Any) -> Any:
    if inspect.iscoroutinefunction(fn):
        return asyncio.run(fn(*args))
    return fn(*args)


def _coerce_reply(result: Any) -> CommandReply:
    if isinstance(result, CommandReply):
        return result
    if isinstance(result, str):
        return ok(result)
    if isinstance(result, tuple) and len(result) == 2:
        return ok(str(result[0]), data=result[1])
    if isinstance(result, dict):
        return CommandReply(
            ok=bool(result.get("ok", True)),
            text=str(result.get("text", "")),
            data=result.get("data"),
        )
    if result is None:
        return ok("")
    return ok(str(result))


class Module:
    """Host bridge and decorator registry for a SnuS Python module."""

    def __init__(self) -> None:
        self.manifest: dict[str, Any] = {}
        self.name: str = ""
        self.kind: str = ""
        self.config: dict[str, Any] = {}
        self._commands: dict[str, Callable[[CommandContext], Any]] = {}
        self._change_patterns: list[tuple[str, Callable[[ChangeEvent], Any]]] = []
        self._named_handlers: dict[str, Callable[[ChangeEvent], Any]] = {}
        self._render_notification: Optional[Callable[..., Any]] = None
        self._tasks: list[Callable[..., Any]] = []

        self._write_lock = threading.Lock()
        self._pending_lock = threading.Lock()
        self._pending: dict[int, tuple[threading.Event, dict[str, Any]]] = {}
        self._next_id = 1
        self._stop_event = threading.Event()
        self._proto_out = sys.stdout
        self._proto_in = sys.stdin

    def command(
        self, name: Optional[str] = None
    ) -> Callable[[Callable[[CommandContext], Any]], Callable[[CommandContext], Any]]:
        def decorator(fn: Callable[[CommandContext], Any]) -> Callable[[CommandContext], Any]:
            cmd_name = name or fn.__name__
            self._commands[cmd_name] = fn
            return fn

        return decorator

    def on_change(
        self, pattern: str = "*"
    ) -> Callable[[Callable[[ChangeEvent], Any]], Callable[[ChangeEvent], Any]]:
        def decorator(fn: Callable[[ChangeEvent], Any]) -> Callable[[ChangeEvent], Any]:
            self._change_patterns.append((pattern, fn))
            return fn

        return decorator

    def handler(
        self, name: Optional[str] = None
    ) -> Callable[[Callable[[ChangeEvent], Any]], Callable[[ChangeEvent], Any]]:
        def decorator(fn: Callable[[ChangeEvent], Any]) -> Callable[[ChangeEvent], Any]:
            handler_name = name or fn.__name__
            self._named_handlers[handler_name] = fn
            return fn

        return decorator

    def render_notification(
        self, fn: Callable[..., Any]
    ) -> Callable[..., Any]:
        self._render_notification = fn
        return fn

    def task(self, fn: Callable[..., Any]) -> Callable[..., Any]:
        self._tasks.append(fn)
        return fn

    def stopping(self) -> bool:
        return self._stop_event.is_set()

    def sleep(self, seconds: float) -> bool:
        """Sleep up to `seconds`, returning True immediately if shutdown was requested."""
        return self._stop_event.wait(timeout=max(0.0, float(seconds)))

    def log(self, message: str, level: str = "info") -> None:
        self._send({"type": "log", "level": level, "message": str(message)})

    def get(self, key: str) -> Any:
        res = self._request("kernel.get", {"key": key})
        return res.get("value")

    def set(self, key: str, value: Any, source: Optional[str] = None) -> Any:
        params: dict[str, Any] = {"key": key, "value": value}
        if source is not None:
            params["source"] = source
        res = self._request("kernel.set", params)
        return res.get("old")

    def list_by_prefix(self, prefix: str = "") -> list[tuple[str, Any]]:
        res = self._request("kernel.list_by_prefix", {"prefix": prefix})
        return [(str(k), v) for k, v in res.get("entries", [])]

    def list_keys(self, prefix: Optional[str] = None) -> list[str]:
        res = self._request("kernel.list_keys", {"prefix": prefix})
        return [str(k) for k in res.get("keys", [])]

    def list_modules(self) -> list[dict[str, Any]]:
        res = self._request("registry.list_modules", {})
        return list(res.get("modules", []))

    def dispatch_command(
        self,
        module: str,
        command: str,
        args: Optional[list[str]] = None,
        account_hash: Optional[str] = None,
    ) -> dict[str, Any]:
        return self._request(
            "registry.dispatch_command",
            {
                "module": module,
                "command": command,
                "args": list(args or []),
                "account_hash": account_hash,
            },
        )

    def render_module_notification(
        self,
        module: str,
        event: ChangeEvent,
        account_hash: Optional[str] = None,
    ) -> Optional[str]:
        res = self._request(
            "registry.render_notification",
            {
                "module": module,
                "event": event.to_dict(),
                "account_hash": account_hash,
            },
        )
        return res.get("text")

    def help(self, module: str) -> Optional[str]:
        res = self._request("registry.help", {"module": module})
        return res.get("help")

    def subscription_start(self, module: str) -> Optional[str]:
        res = self._request("registry.subscription_start", {"module": module})
        return res.get("text")

    def _send(self, payload: dict[str, Any]) -> None:
        line = json.dumps(payload, separators=(",", ":")) + "\n"
        with self._write_lock:
            self._proto_out.write(line)
            self._proto_out.flush()

    def _request(self, method: str, params: dict[str, Any], timeout: float = 30.0) -> Any:
        if self._stop_event.is_set():
            raise RuntimeError("module is shutting down")
        ev = threading.Event()
        box: dict[str, Any] = {}
        with self._pending_lock:
            req_id = self._next_id
            self._next_id += 1
            self._pending[req_id] = (ev, box)
        try:
            self._send({"type": "req", "id": req_id, "method": method, "params": params})
            if not ev.wait(timeout=timeout):
                raise TimeoutError(f"RPC '{method}' timed out after {timeout}s")
            if "error" in box:
                raise RuntimeError(box["error"])
            return box.get("result")
        finally:
            with self._pending_lock:
                self._pending.pop(req_id, None)

    def _fail_all_pending(self, reason: str) -> None:
        with self._pending_lock:
            items = list(self._pending.values())
            self._pending.clear()
        for ev, box in items:
            box["error"] = reason
            ev.set()

    def _handle_request(self, msg: dict[str, Any]) -> None:
        req_id = msg.get("id")
        method = msg.get("method")
        params = msg.get("params") or {}
        try:
            if method == "command":
                result = self._run_command(params)
            elif method == "render_notification":
                result = self._run_render_notification(params)
            elif method == "shutdown":
                self._stop_event.set()
                self._fail_all_pending("shutdown requested")
                result = {"ok": True}
            else:
                raise ValueError(f"unknown host method '{method}'")
            if req_id is not None:
                self._send({"type": "res", "id": req_id, "ok": True, "result": result})
        except Exception as exc:
            if req_id is not None:
                self._send(
                    {"type": "res", "id": req_id, "ok": False, "error": str(exc)}
                )

    def _run_command(self, params: dict[str, Any]) -> dict[str, Any]:
        command = str(params.get("command", ""))
        fn = self._commands.get(command)
        if fn is None:
            return err(f"command '{self.name} {command}' has no Python handler").to_dict()
        ctx = CommandContext(
            module_name=self.name,
            command=command,
            args=[str(a) for a in (params.get("args") or [])],
            account_hash=params.get("account_hash"),
            config=params.get("config") or self.config,
            module=self,
        )
        try:
            reply = _coerce_reply(_invoke_callable(fn, ctx))
        except Exception as exc:
            self.log(f"command '{command}' failed: {exc}", level="error")
            reply = err(f"command failed: {exc}")
        return reply.to_dict()

    def _run_render_notification(self, params: dict[str, Any]) -> dict[str, Any]:
        if self._render_notification is None:
            return {"text": None}
        event = ChangeEvent.from_dict(params.get("event") or {})
        account_hash = params.get("account_hash")
        sig = inspect.signature(self._render_notification)
        positional = [
            p
            for p in sig.parameters.values()
            if p.kind
            in (
                inspect.Parameter.POSITIONAL_ONLY,
                inspect.Parameter.POSITIONAL_OR_KEYWORD,
                inspect.Parameter.VAR_POSITIONAL,
            )
        ]
        has_varargs = any(
            p.kind == inspect.Parameter.VAR_POSITIONAL
            for p in sig.parameters.values()
        )
        if has_varargs or len(positional) >= 2:
            text = _invoke_callable(self._render_notification, event, account_hash)
        else:
            text = _invoke_callable(self._render_notification, event)
        return {"text": None if text is None else str(text)}

    def _handle_event(self, raw_event: dict[str, Any]) -> None:
        event = ChangeEvent.from_dict(raw_event)
        matched: list[Callable[[ChangeEvent], Any]] = []

        on_change = self.manifest.get("on_change") or {}
        if event.key in on_change:
            spec = on_change[event.key]
            handler_name = spec if isinstance(spec, str) else spec.get("handler")
            if handler_name and handler_name in self._named_handlers:
                matched.append(self._named_handlers[handler_name])
        else:
            for pattern, spec in on_change.items():
                if _matches_pattern(pattern, event.key):
                    handler_name = (
                        spec if isinstance(spec, str) else spec.get("handler")
                    )
                    if handler_name and handler_name in self._named_handlers:
                        matched.append(self._named_handlers[handler_name])

        for pattern, fn in self._change_patterns:
            if _matches_pattern(pattern, event.key) and fn not in matched:
                matched.append(fn)

        for fn in matched:
            try:
                _invoke_callable(fn, event)
            except Exception as exc:
                self.log(
                    f"on_change handler failed for '{event.key}': {exc}",
                    level="error",
                )

    def _run_task(self, fn: Callable[..., Any]) -> None:
        sig = inspect.signature(fn)
        positional = [
            p
            for p in sig.parameters.values()
            if p.kind
            in (
                inspect.Parameter.POSITIONAL_ONLY,
                inspect.Parameter.POSITIONAL_OR_KEYWORD,
                inspect.Parameter.VAR_POSITIONAL,
            )
        ]
        try:
            if positional:
                _invoke_callable(fn, self)
            else:
                _invoke_callable(fn)
        except Exception as exc:
            self.log(f"task '{fn.__name__}' exited with error: {exc}", level="error")

    def run(self) -> None:
        """Start the module RPC loop and registered background tasks."""
        # Redirect regular print() calls away from the stdout JSON-RPC pipe.
        sys.stdout = sys.stderr

        init_line = self._proto_in.readline()
        if not init_line:
            return
        init_msg = json.loads(init_line)
        if init_msg.get("type") != "init":
            raise RuntimeError(f"expected init message, got {init_msg.get('type')!r}")

        self.manifest = init_msg.get("manifest") or {}
        self.name = str(self.manifest.get("name", ""))
        self.kind = str(self.manifest.get("kind", ""))
        self.config = dict(self.manifest.get("config") or {})

        self._send(
            {
                "type": "ready",
                "commands": sorted(self._commands.keys()),
                "has_render_notification": self._render_notification is not None,
            }
        )

        max_workers = max(4, 4 + len(self._tasks))
        with ThreadPoolExecutor(max_workers=max_workers) as pool:
            for task_fn in self._tasks:
                pool.submit(self._run_task, task_fn)

            while not self._stop_event.is_set():
                line = self._proto_in.readline()
                if not line:
                    self._stop_event.set()
                    self._fail_all_pending("host closed stdin")
                    break
                line = line.strip()
                if not line:
                    continue
                msg = json.loads(line)
                msg_type = msg.get("type")
                if msg_type == "res":
                    req_id = msg.get("id")
                    with self._pending_lock:
                        entry = self._pending.get(req_id)
                    if entry is not None:
                        ev, box = entry
                        if msg.get("ok"):
                            box["result"] = msg.get("result")
                        else:
                            box["error"] = str(msg.get("error") or "RPC failed")
                        ev.set()
                elif msg_type == "req":
                    if msg.get("method") == "shutdown":
                        self._handle_request(msg)
                        break
                    pool.submit(self._handle_request, msg)
                elif msg_type == "event":
                    raw_event = msg.get("event") or {}
                    pool.submit(self._handle_event, raw_event)
