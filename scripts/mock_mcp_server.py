#!/usr/bin/env python3
"""
SinoCode MCP 集成测试用 Mock Server

实现最小化的 MCP stdio 协议：
- initialize / notifications/initialized
- tools/list
- tools/call
- logging/setLogLevel
- notifications/cancelled

兼容 Claude Code 的 mcp.json 配置格式。
"""

import json
import sys


def send(msg: dict) -> None:
    data = json.dumps(msg, ensure_ascii=False).encode("utf-8")
    header = f"Content-Length: {len(data)}\r\n\r\n".encode("utf-8")
    sys.stdout.buffer.write(header + data)
    sys.stdout.buffer.flush()


def read() -> dict | None:
    line = sys.stdin.buffer.readline()
    if not line:
        return None
    try:
        content_length = int(line.decode("utf-8").split(":", 1)[1].strip())
    except (IndexError, ValueError):
        return None
    # 读取空行
    sys.stdin.buffer.readline()
    data = sys.stdin.buffer.read(content_length).decode("utf-8")
    return json.loads(data)


def handle(req: dict) -> None:
    method = req.get("method")
    req_id = req.get("id")
    params = req.get("params", {})

    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": {
                    "tools": {},
                    "logging": {},
                    "prompts": {},
                    "resources": {}
                },
                "serverInfo": {"name": "mock-mcp-server", "version": "1.0.0"}
            }
        })

    elif method == "notifications/initialized":
        pass

    elif method == "tools/list":
        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "tools": [
                    {
                        "name": "mock_echo",
                        "description": "A mock echo tool for integration testing",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "message": {"type": "string", "description": "Message to echo"}
                            },
                            "required": ["message"]
                        }
                    },
                    {
                        "name": "mock_add",
                        "description": "Add two numbers",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "a": {"type": "number"},
                                "b": {"type": "number"}
                            },
                            "required": ["a", "b"]
                        }
                    }
                ]
            }
        })

    elif method == "tools/call":
        name = params.get("name")
        args = params.get("arguments", {})

        if name == "mock_echo":
            message = args.get("message", "")
            text = f"Echo: {message}"
        elif name == "mock_add":
            a = args.get("a", 0)
            b = args.get("b", 0)
            text = f"Result: {a + b}"
        else:
            send({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {"code": -32601, "message": f"Unknown tool: {name}"}
            })
            return

        send({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "content": [{"type": "text", "text": text}],
                "isError": False
            }
        })

    elif method == "logging/setLogLevel":
        send({"jsonrpc": "2.0", "id": req_id, "result": None})

    elif method == "notifications/cancelled":
        pass

    else:
        if req_id is not None:
            send({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {"code": -32601, "message": f"Method not found: {method}"}
            })


def main() -> None:
    while True:
        req = read()
        if req is None:
            break
        handle(req)


if __name__ == "__main__":
    main()
