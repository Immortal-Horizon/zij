"""Small engine-free Python client for Zij Agent's local daemon protocol."""

from __future__ import annotations

import socket
from pathlib import Path
from typing import Any

from zij_wire import ProtocolError, request


class ZijDaemonClient:
    """One request/response connection to a local Zij daemon.

    The daemon closes ordinary responses after sending them, so each method
    opens a fresh Unix socket. Keeping that lifecycle explicit prevents a
    disconnected stream from being mistaken for a durable session failure.
    """

    def __init__(self, socket_path: str | Path):
        self.socket_path = str(socket_path)

    def call(self, operation: str, **fields: Any) -> dict[str, Any]:
        if not hasattr(socket, "AF_UNIX"):
            raise OSError("the Python reference client currently requires Unix sockets")
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
            stream.connect(self.socket_path)
            response = request(stream, operation, **fields)
        if response.get("status") not in {"ok", "stale"}:
            data = response.get("data")
            message = data.get("error") if isinstance(data, dict) else None
            raise ProtocolError(message or f"daemon operation {operation!r} failed")
        return response

    def health(self) -> dict[str, Any]:
        """Return the daemon health response."""
        return self.call("health")

    def sessions(self, workspace: str, limit: int = 20) -> list[dict[str, Any]]:
        """List durable sessions for one workspace."""
        response = self.call("sessions.list", workspace=workspace, limit=limit)
        data = response.get("data")
        if not isinstance(data, list):
            raise ProtocolError("sessions.list returned a non-list data value")
        return [item for item in data if isinstance(item, dict)]

