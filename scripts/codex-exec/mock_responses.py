#!/usr/bin/env python3
"""A local model endpoint for the probes of `codex exec`. It uses no login.

    mock_responses.py <port-file> <log-file>

It listens on a free port of 127.0.0.1 and writes the port to <port-file>.
A line of the last user message selects the answer:

    RUN <command>   one call of the shell tool, then the text "MOCK DONE"
    HANG            no answer for 60 seconds
    FAIL            HTTP 400
    other text      the text "MOCK DONE"

<log-file> gets one JSON line for each request, without the headers.
"""

import http.server
import json
import os
import re
import sys
import time


def last_user_text(items):
    for item in reversed(items):
        if item.get("type") == "message" and item.get("role") == "user":
            return "".join(part.get("text", "") for part in item["content"])
    return ""


def order(text):
    found = re.search(r"^(RUN .+|HANG|FAIL)$", text, re.MULTILINE)
    return found.group(1) if found else ""


class Handler(http.server.BaseHTTPRequestHandler):
    count = 0

    def log_message(self, *args):
        pass

    def do_GET(self):
        self.send_error(404)

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["content-length"])))
        items = body["input"]
        Handler.count += 1
        number = Handler.count
        text = order(last_user_text(items))
        users = [last_user_text([i]) for i in items if i.get("role") == "user"]
        with open(sys.argv[2], "a") as log:
            log.write(json.dumps({"model": body.get("model"),
                                  "reasoning": body.get("reasoning"),
                                  "users": users,
                                  "last": items[-1]}) + "\n")
        if text == "FAIL":
            self.send_error(400)
            return
        if text == "HANG":
            time.sleep(60)
            return
        if text.startswith("RUN ") and items[-1].get("type") != "function_call_output":
            item = {"type": "function_call", "id": f"f{number}", "call_id": f"c{number}",
                    "name": "exec_command",
                    "arguments": json.dumps({"cmd": text[4:], "yield_time_ms": 30000})}
        else:
            item = {"type": "message", "role": "assistant", "id": f"m{number}",
                    "content": [{"type": "output_text", "text": "MOCK DONE"}]}
        usage = {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}
        events = [
            {"type": "response.created", "response": {"id": f"r{number}"}},
            {"type": "response.output_item.done", "item": item},
            {"type": "response.completed", "response": {"id": f"r{number}", "usage": usage}},
        ]
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()
        for event in events:
            data = f"event: {event['type']}\ndata: {json.dumps(event)}\n\n"
            self.wfile.write(data.encode())


server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
with open(sys.argv[1] + ".new", "w") as file:
    file.write(str(server.server_port))
os.rename(sys.argv[1] + ".new", sys.argv[1])
server.serve_forever()
