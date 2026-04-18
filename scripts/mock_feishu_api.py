from __future__ import annotations

import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse


STATE = {
    "stage": "diagnose",
    "replies": [],
}

ROOT_MESSAGE = {
    "message_id": "diag-msg",
    "body": {
        "content": json.dumps(
            {
                "text": "@枢 请只检查 README.md 是否已经包含 preflight 相关说明，给出简短诊断，不要大范围搜索。"
            }
        )
    },
    "sender": {"sender_type": "developer"},
    "create_time": "1776528000000",
}

REPAIR_MESSAGE = {
    "message_id": "repair-msg",
    "body": {
        "content": json.dumps(
            {
                "text": "继续修复：如果隔离工作区里的 README.md 末尾还没有 `<!-- smoke-repair -->`，就追加这一行。"
            }
        )
    },
    "sender": {"sender_type": "developer"},
    "create_time": "1776528060000",
}


class Handler(BaseHTTPRequestHandler):
    def _write_json(self, payload: dict, status: int = 200) -> None:
        body = json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self) -> None:
        length = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(length) if length else b""
        body = json.loads(raw.decode("utf-8") or "{}")

        if self.path == "/open-apis/auth/v3/tenant_access_token/internal":
            self._write_json(
                {
                    "code": 0,
                    "msg": "success",
                    "tenant_access_token": "mock-token",
                    "expire": 7200,
                }
            )
            return

        if self.path.startswith("/__stage"):
            stage = body.get("stage", "diagnose")
            STATE["stage"] = stage
            self._write_json({"ok": True, "stage": stage})
            return

        if self.path.startswith("/open-apis/im/v1/messages/") and self.path.endswith("/reply"):
            STATE["replies"].append(body)
            print(f"reply[{len(STATE['replies'])}]: {json.dumps(body, ensure_ascii=False)}", flush=True)
            self._write_json({"code": 0, "msg": "success", "data": {}})
            return

        self._write_json({"error": "not found"}, status=404)

    def do_GET(self) -> None:
        parsed = urlparse(self.path)
        if parsed.path == "/__replies":
            self._write_json({"replies": STATE["replies"], "stage": STATE["stage"]})
            return

        if parsed.path == "/open-apis/im/v1/messages/diag-msg":
            self._write_json({"code": 0, "msg": "success", "data": {"message": ROOT_MESSAGE}})
            return

        if parsed.path == "/open-apis/im/v1/messages/repair-msg":
            self._write_json({"code": 0, "msg": "success", "data": {"message": REPAIR_MESSAGE}})
            return

        if parsed.path == "/open-apis/im/v1/messages/diag-msg/replies":
            items = [REPAIR_MESSAGE] if STATE["stage"] == "repair" else []
            self._write_json({"code": 0, "msg": "success", "data": {"items": items}})
            return

        self._write_json({"error": "not found"}, status=404)

    def log_message(self, fmt: str, *args) -> None:
        sys.stdout.write(f"[mock-feishu] {self.address_string()} - {fmt % args}\n")
        sys.stdout.flush()


def main() -> None:
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 19090
    server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    print(f"mock feishu api listening on http://127.0.0.1:{port}/open-apis", flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
