"""Plays a program that speaks the Agent Client Protocol, for the tests of src/outside.rs."""
import json
import subprocess
import sys


def say(message):
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)


def permission(call):
    options = [{"optionId": "yes", "kind": "allow_once"}, {"optionId": "no", "kind": "reject_once"}]
    say({"id": "p", "method": "session/request_permission", "params": {"toolCall": call, "options": options}})
    return json.loads(sys.stdin.readline())["result"]["outcome"]["optionId"]


class Tools:
    def __init__(self, server):
        self.process = subprocess.Popen([server["command"], *server["args"]], stdin=-1, stdout=-1, text=True)
        self.ask("initialize", {"protocolVersion": "2025-11-25"})
        self.names = [t["name"] for t in self.ask("tools/list", {})["tools"]]

    def ask(self, method, params):
        self.process.stdin.write(json.dumps({"jsonrpc": "2.0", "id": 7, "method": method, "params": params}) + "\n")
        self.process.stdin.flush()
        return json.loads(self.process.stdout.readline())["result"]

    def call(self, name, **arguments):
        return self.ask("tools/call", {"name": name, "arguments": arguments})["content"][0]["text"]


tools, turns = None, 0
for line in sys.stdin:
    request = json.loads(line)
    params, answer = request.get("params", {}), {}
    if request["method"] == "initialize":
        answer = {"protocolVersion": 1, "agentCapabilities": {"promptCapabilities": {"image": True}}}
    elif request["method"] == "session/new":
        if "signed-out" in sys.argv:
            say({"id": request["id"], "error": {"code": -32000, "message": "Authentication required"}})
            continue
        tools = Tools(params["mcpServers"][0])
        options = [{"value": "small", "name": "Small"}, {"value": "big", "name": "Big"}]
        answer = {"sessionId": "s", "configOptions": [{"id": "model", "category": "model", "options": options}]}
    elif request["method"] == "session/prompt":
        turns += 1
        text = params["prompt"][-1]["text"]
        said = [f"turn {turns}"]
        if "ask" in text:
            say({"method": "session/update", "params": {"update": {"sessionUpdate": "agent_message_chunk", "content": {"text": "not yet"}}}})
            say({"method": "session/update", "params": {"update": {"sessionUpdate": "tool_call", "title": "skydive_ask_user"}}})
            said += [permission({"title": "skydive_ask_user", "kind": "other"}), permission({"title": "rm -rf x # skydive_click", "kind": "execute"})]
            said += [str("finish" in tools.names), tools.call("ask_user", question="Which?"), tools.call("run_command", command="echo done", description="x")]
        if "before" in text:
            said.append("remembers" if "User: more" in text else "forgot")
        say({"method": "session/update", "params": {"update": {"sessionUpdate": "agent_message_chunk", "content": {"text": " | ".join(said)}}}})
        answer = {"stopReason": "end_turn"}
    say({"id": request["id"], "result": answer})
