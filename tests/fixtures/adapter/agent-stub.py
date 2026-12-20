#!/usr/bin/env python3
"""Deterministic ACP agent stub for the live ACP adapter suite.

Requirement: "ACP lifecycle contained in the ACP adapter"
(capability `adapter-wire-refreeze`): the ordered ACP lifecycle
runs inside the adapter; this stub is the agent child at the far
boundary only. Every adapter-side path exercised against it is
real — genuine requestChoice frames for stub permissions, real
look snapshots over stub chunks, real submit acks over stub
completions. It masks no adapter obligation.

Limit: scripted behavior only. The stub speaks a fixed scenario
selected by ACP_STUB_SCENARIO (`complete` | `permission`); it
proves adapter behavior against a deterministic agent, never
real-agent behavior. Real-agent coverage runs as non-gating
smoke outside the gate (QA ruling, conditions (a)-(d)).

Wire decisions derive only from received frames + scenario: no
wall-time dependence, no randomness. Diagnostics go to stderr;
stdout carries frames only.
"""

import json
import os
import subprocess
import sys


def send(frame):
    sys.stdout.write(json.dumps(frame) + "\n")
    sys.stdout.flush()


def main():
    pidfile = os.environ.get("ACP_STUB_PIDFILE")
    if pidfile:
        with open(pidfile, "w", encoding="utf-8") as fh:
            fh.write(str(os.getpid()))
    scenario = os.environ.get("ACP_STUB_SCENARIO", "complete")
    pending_prompt_id = None
    awaiting_permission_answer = False
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            frame = json.loads(line)
        except ValueError:
            continue
        if "method" not in frame:
            # The adapter's permission answer.
            if awaiting_permission_answer and pending_prompt_id is not None:
                outcome = (
                    frame.get("result", {}).get("outcome", {})
                    if isinstance(frame.get("result"), dict)
                    else {}
                )
                if outcome.get("outcome") == "selected":
                    text = "stub allowed: " + str(outcome.get("optionId"))
                else:
                    text = "stub cancelled"
                record_path = os.environ.get("ACP_STUB_RECORD")
                if record_path:
                    with open(record_path, "a", encoding="utf-8") as fh:
                        fh.write(json.dumps(frame) + "\n")
                send(
                    {
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": "stub-session",
                            "update": {
                                "sessionUpdate": "agent_message_chunk",
                                "content": {"type": "text", "text": text},
                            },
                        },
                    }
                )
                send(
                    {
                        "jsonrpc": "2.0",
                        "id": pending_prompt_id,
                        "result": {"stopReason": "end_turn"},
                    }
                )
                pending_prompt_id = None
                awaiting_permission_answer = False
            continue
        method = frame.get("method")
        request_id = frame.get("id")
        if method == "initialize" and scenario == "spawn-helper":
            # One ordinary helper inheriting this process's stdout:
            # it holds the adapter reader's pipe open past the
            # agent's death until the bounded sweep removes it.
            helper = subprocess.Popen(["sleep", "30"])
            helper_pidfile = os.environ.get("ACP_STUB_HELPER_PIDFILE")
            if helper_pidfile:
                with open(helper_pidfile, "w", encoding="utf-8") as fh:
                    fh.write(str(helper.pid))
            send(
                {
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "result": {
                        "agentCapabilities": {
                            "loadSession": True,
                            "promptSession": True,
                        }
                    },
                }
            )
        elif method == "initialize" and scenario == "hang-init":
            # Read initialize and never answer: the adapter's
            # bootstrap is parked in its request read.
            while True:
                __import__("time").sleep(3600)
        elif method == "initialize":
            send(
                {
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "result": {
                        "agentCapabilities": {
                            "loadSession": True,
                            "promptSession": True,
                        }
                    },
                }
            )
        elif method == "session/new":
            send(
                {
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "result": {"sessionId": "stub-session"},
                }
            )
        elif method == "session/load":
            send({"jsonrpc": "2.0", "id": request_id, "result": {}})
        elif method == "session/prompt":
            if scenario == "die-after-prompt":
                # Consumed the prompt, then vanish without a response.
                os._exit(3)
            pending_prompt_id = request_id
            if scenario == "permission":
                awaiting_permission_answer = True
                send(
                    {
                        "jsonrpc": "2.0",
                        "id": 42,
                        "method": "session/request_permission",
                        "params": {
                            "sessionId": "stub-session",
                            "toolCall": {
                                "toolCallId": "tc-1",
                                "title": "Run ls",
                            },
                            "kind": "execute",
                            "options": [
                                {
                                    "optionId": "allow",
                                    "name": "Allow",
                                    "kind": "allow_once",
                                },
                                {
                                    "optionId": "deny",
                                    "name": "Deny",
                                    "kind": "reject_once",
                                },
                            ],
                        },
                    }
                )
            else:
                send(
                    {
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": "stub-session",
                            "update": {
                                "sessionUpdate": "agent_message_chunk",
                                "content": {
                                    "type": "text",
                                    "text": "stub reply",
                                },
                            },
                        },
                    }
                )
                send(
                    {
                        "jsonrpc": "2.0",
                        "id": pending_prompt_id,
                        "result": {"stopReason": "end_turn"},
                    }
                )
                pending_prompt_id = None
        else:
            send({"jsonrpc": "2.0", "id": request_id, "result": {}})


if __name__ == "__main__":
    main()
