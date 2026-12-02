#!/usr/bin/env python3
"""A stand-in for `copilot --acp --stdio`, for the client's end-to-end tests.

It speaks ACP v1 as the spec at agentclientprotocol.com describes it:
newline-delimited JSON-RPC 2.0 on stdio. Everything it receives is appended to
acp.log beside this script, so each test (which runs its own copy) can check
what the client sent without sharing environment variables.

A file named `mode` beside the script containing `old` makes it behave like a
CLI too old to know --acp. A prompt containing SLOW waits for session/cancel.
"""
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
LOG = os.path.join(HERE, "acp.log")
try:
    with open(os.path.join(HERE, "mode"), encoding="utf-8") as f:
        MODE = f.read().strip()
except OSError:
    MODE = ""


def log(kind, payload):
    if LOG:
        with open(LOG, "a", encoding="utf-8") as f:
            f.write(json.dumps({"kind": kind, "payload": payload}) + "\n")


def send(msg):
    sys.stdout.write(json.dumps(msg) + "\n")
    sys.stdout.flush()


def update(session, body):
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session, "update": body}})


def read():
    line = sys.stdin.readline()
    if not line:
        sys.exit(0)
    msg = json.loads(line)
    log("in", msg)
    return msg


def ask_permission(session, req_id, call_id):
    send({"jsonrpc": "2.0", "id": req_id, "method": "session/request_permission", "params": {
        "sessionId": session,
        "toolCall": {"toolCallId": call_id},
        "options": [
            {"optionId": "yes", "name": "Allow", "kind": "allow_once"},
            {"optionId": "always", "name": "Always", "kind": "allow_always"},
            {"optionId": "no", "name": "Reject", "kind": "reject_once"},
        ],
    }})
    while True:
        msg = read()
        if msg.get("id") == req_id and "method" not in msg:
            outcome = msg.get("result", {}).get("outcome", {})
            log("permission", {"call": call_id, "outcome": outcome})
            return outcome.get("optionId") == "yes" or outcome.get("optionId") == "always"


MODEL = {"id": "model", "name": "Model", "category": "model", "type": "select",
         "currentValue": "claude-sonnet-5.5",
         "options": [{"value": "claude-sonnet-5.5", "name": "Claude Sonnet 5.5"},
                     {"value": "gpt-5.4", "name": "GPT-5.4"}]}

if MODE == "old":
    sys.stderr.write("error: unknown option '--acp'\n")
    sys.stderr.flush()
    sys.exit(1)

sys.stderr.write("fake agent started with " + " ".join(sys.argv[1:]) + "\n")
sys.stderr.flush()
log("argv", sys.argv[1:])
log("cwd", os.getcwd())

cwd = None
while True:
    msg = read()
    method, mid, params = msg.get("method"), msg.get("id"), msg.get("params", {})

    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {
            "protocolVersion": 1,
            "agentCapabilities": {"loadSession": False,
                                  "promptCapabilities": {"image": True, "audio": False, "embeddedContext": True}},
            "authMethods": [],
            "agentInfo": {"name": "fake-copilot", "version": "0.0.1"},
        }})
    elif method == "session/new":
        cwd = params["cwd"]
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "sess-%d" % mid, "configOptions": [MODEL]}})
    elif method == "session/set_config_option":
        MODEL["currentValue"] = params["value"]
        send({"jsonrpc": "2.0", "id": mid, "result": {"configOptions": [MODEL]}})
    elif method == "session/prompt":
        session = params["sessionId"]
        text = " ".join(b.get("text", "") for b in params["prompt"] if b.get("type") == "text")

        if "SLOW" in text:
            update(session, {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "thinking slowly"}})
            while True:
                m = read()
                if m.get("method") == "session/cancel":
                    send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "cancelled"}})
                    break
            continue

        update(session, {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "Let me look."}})
        update(session, {"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Read a.md", "kind": "read",
                         "status": "in_progress", "locations": [{"path": os.path.join(cwd, "a.md")}]})
        update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed"})

        # A request the client never advertised: it must answer -32601.
        send({"jsonrpc": "2.0", "id": "fs-1", "method": "fs/read_text_file", "params": {"sessionId": session, "path": "/x"}})
        while True:
            m = read()
            if m.get("id") == "fs-1":
                break

        update(session, {"sessionUpdate": "tool_call", "toolCallId": "t2", "title": "Delete a.md", "kind": "delete",
                         "status": "pending", "locations": [{"path": os.path.join(cwd, "a.md")}]})
        ok = ask_permission(session, "perm-1", "t2")
        update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "t2", "status": "completed" if ok else "failed"})

        update(session, {"sessionUpdate": "tool_call", "toolCallId": "t3", "title": "Edit a.md", "kind": "edit",
                         "status": "pending", "locations": [{"path": os.path.join(cwd, "a.md")}]})
        ok = ask_permission(session, "perm-2", "t3")
        update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "t3", "status": "completed" if ok else "failed"})

        update(session, {"sessionUpdate": "tool_call", "toolCallId": "t4", "title": "Read secrets", "kind": "read",
                         "status": "pending", "locations": [{"path": "/etc/shadow"}]})
        ok = ask_permission(session, "perm-3", "t4")
        update(session, {"sessionUpdate": "tool_call_update", "toolCallId": "t4", "status": "completed" if ok else "failed"})

        for chunk in ["The answer is ", "in a.md.\n\nSources:\n", "a.md:3\n", "invented.md:9\n"]:
            update(session, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": chunk}})
        update(session, {"sessionUpdate": "usage_update", "used": 1200, "size": 200000})
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
    elif method == "session/cancel":
        pass
    elif mid is not None:
        send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "unknown method " + str(method)}})
