#!/usr/bin/env python3
# 可参数化的假上游：端到端脚本共用一个实现，差异全部走命令行参数。
#
# 用法: fake_upstream.py --port N [选项]
#   --port N              监听端口（必填）
#   --record FILE         把收到的 POST 记到 FILE
#   --record-mode append|overwrite   默认 append
#   --record-path         记录里带上请求路径前缀（默认只记 body）
#   --record-limit N      记录 body 的截断字节数（默认 120；0 = 不截断）
#   --models ID[,ID...]   响应 GET /models（缺省不回 /models，返回 404）
#   --usage P,C           响应体 usage 的 prompt_tokens/completion_tokens（默认 3,1）
#   --chat-model NAME     响应体里的 model（默认 m1）
#   --status N            POST 一律回该状态码（默认 200）
#   --raw-body TEXT       POST 直接回该原始文本（给坏 JSON / 空流之类的场景）
#
# 行为说明：
#   * 只监听 127.0.0.1；
#   * 传了 --models 时，任意 GET 都回模型列表（现有几个引擎版本都会 GET /v1/models）；
#   * --record-mode overwrite 是每次 POST 覆盖整份记录（只留最后一次），append 是追加；
#   * --record-path 打开时，每行写成 `<请求路径> <body>`（body 按 --record-limit 截断）。
import argparse
import json
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

_LOCK = threading.Lock()


def parse_usage(text):
    parts = text.split(",")
    if len(parts) != 2:
        raise SystemExit(f"--usage 需要 P,C 两段，收到：{text}")
    try:
        return int(parts[0]), int(parts[1])
    except ValueError:
        raise SystemExit(f"--usage 需要两个整数，收到：{text}")


def parse_args(argv):
    ap = argparse.ArgumentParser(description="端到端测试用可参数化假上游")
    ap.add_argument("--port", type=int, required=True)
    ap.add_argument("--record", default=None)
    ap.add_argument("--record-mode", choices=("append", "overwrite"), default="append")
    ap.add_argument("--record-path", action="store_true")
    ap.add_argument("--record-limit", type=int, default=120)
    ap.add_argument("--models", default=None)
    ap.add_argument("--usage", default="3,1")
    ap.add_argument("--chat-model", default="m1")
    ap.add_argument("--status", type=int, default=200)
    ap.add_argument("--raw-body", default=None)
    return ap.parse_args(argv)


def make_handler(cfg):
    class Handler(BaseHTTPRequestHandler):
        def _send(self, status, body):
            self.send_response(status)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            if cfg["models"]:
                data = [{"id": m, "object": "model"} for m in cfg["models"]]
                self._send(200, json.dumps({"object": "list", "data": data}).encode())
            else:
                self._send(404, b'{"error":{"message":"fake upstream: no /models"}}')

        def do_POST(self):
            raw = b""
            n = int(self.headers.get("content-length", 0) or 0)
            if n > 0:
                raw = self.rfile.read(n)
            self._record(raw)
            if cfg["raw_body"] is not None:
                self._send(cfg["status"], cfg["raw_body"].encode())
                return
            p, c = cfg["usage"]
            body = json.dumps({
                "id": "chatcmpl-fake",
                "object": "chat.completion",
                "model": cfg["chat_model"],
                "choices": [{"index": 0,
                             "message": {"role": "assistant", "content": "ok"},
                             "finish_reason": "stop"}],
                "usage": {"prompt_tokens": p, "completion_tokens": c, "total_tokens": p + c},
            }).encode()
            self._send(cfg["status"], body)

        def _record(self, raw):
            path = cfg["record"]
            if not path:
                return
            limit = cfg["record_limit"]
            if limit and limit > 0:          # 0（或负数）= 不截断，记完整 body
                raw = raw[:limit]
            text = raw.decode("utf-8", "replace")
            if cfg["record_path"]:
                text = f"{self.path} {text}"
            with _LOCK:
                mode = "w" if cfg["record_mode"] == "overwrite" else "a"
                with open(path, mode) as f:
                    f.write(text + "\n")

        def log_message(self, *a):
            pass

    return Handler


def main():
    args = parse_args(sys.argv[1:])
    cfg = {
        "record": args.record,
        "record_mode": args.record_mode,
        "record_path": args.record_path,
        "record_limit": args.record_limit,
        "models": [m for m in (args.models or "").split(",") if m],
        "usage": parse_usage(args.usage),
        "chat_model": args.chat_model,
        "status": args.status,
        "raw_body": args.raw_body,
    }
    srv = ThreadingHTTPServer(("127.0.0.1", args.port), make_handler(cfg))
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
