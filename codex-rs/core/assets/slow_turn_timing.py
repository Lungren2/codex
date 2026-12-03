"""Reduce a completed local rollout to timing evidence for the native retro worker."""
from bisect import bisect_left, bisect_right
from datetime import datetime
import json
import mmap
import os
from pathlib import Path
import re
import sqlite3
import sys
from urllib.parse import quote

CHUNK_BYTES = 128 * 1024
FILE_TOOLS = {"read", "read_file", "edit", "edit_file", "write", "write_file",
              "apply_patch", "multiedit", "view_file", "replace_string_in_file"}
USER_TOOLS = {"request_user_input", "request_permissions", "request_approval"}
TIMER_TOOLS = {"sleep", "start-sleep", "timer", "wait_for_timer"}
IDLE_TOOLS = {"wait_agent", "wait_threads", "wait_for_message", "wait_for_agent"}
WATCH_TOOLS = {"watch_run", "watch_ci", "watch_logs", "watch_thread", "tail_logs"}
CALLS = {"function_call", "custom_tool_call"}
OUTPUTS = {"function_call_output", "custom_tool_call_output"}
USER_TRIGGERS = {None, "composer", "edit_user_message", "retry_turn", "regenerate"}
MARKER = re.compile(rb'(?m)^\{"timestamp":"[^"]+","(?:ordinal":[0-9]+,")?type":"event_msg","payload":\{"type":"(?:task_started|turn_started)"')
INTEREST = re.compile(
    rb'^\{"timestamp":"[^"]+","(?:ordinal":[0-9]+,")?type":"(?:token_usage_record"|(?:event_msg|response_item)",'
    rb'"payload":\{"type":"(?:task_started|turn_started|task_complete|turn_complete|turn_aborted|'
    rb'user_message|item_completed|function_call|custom_tool_call|function_call_output|custom_tool_call_output)")'
)
SHELL_TOKEN = re.compile(
    r"""(?P<here><<-?\s*['"]?([A-Za-z_]\w*)['"]?)|"""
    r"""(?P<quote>@"\r?\n[\s\S]*?^"@|@'\r?\n[\s\S]*?^'@|"(?:[`\\].|[^"\\])*"|'(?:''|[^'])*')|"""
    r"""(?P<escape>[\\`](?:\r?\n|.))|(?P<split>\r?\n|&&|\|\||[;&|])|"""
    r"""(?P<comment>\#[^\n]*)|(?P<word>[^\s;&|"'#`\\<]+|[^\s])""", re.M
)
SESSION_ID = re.compile(r"Process running with session ID (\d+)")
TURN_STARTED = {"task_started", "turn_started"}
TURN_ENDED = {"task_complete", "turn_complete", "turn_aborted"}
def stamp(value):
    return datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp()


def indexed_offset(path, wanted):
    """Use Codex's existing history projection when this is an indexed rollout."""
    file = Path(path)
    session = re.search(r"([0-9a-f-]{36})$", file.stem)
    if not wanted or not session:
        return None
    root = next((p.parent for p in file.parents if p.name in {"sessions", "archived_sessions"}), None)
    if root is None:
        return None
    try:
        db = sqlite3.connect("file:" + quote(os.path.abspath(root / "thread_history_1.sqlite").replace(os.sep, "/"), safe="/:") + "?mode=ro",
                             uri=True, timeout=0)
        try:
            row = db.execute("SELECT rollout_byte_offset FROM thread_turns WHERE thread_id=? AND turn_id=?",
                             (session[1], wanted)).fetchone()
            return row[0] if row else None
        finally:
            db.close()
    except sqlite3.Error:
        return None


def turn_boundary(view, path, wanted):
    def matches(offset):
        if offset is None or not 0 <= offset < len(view) or (offset and view[offset-1] != 10) or not MARKER.match(view[offset:offset + 256]):
            return False
        end = view.find(b"\n", offset)
        return end >= 0 and (wanted is None or json.loads(view[offset:end])["payload"]["turn_id"] == wanted)

    indexed = indexed_offset(path, wanted) if len(view) > CHUNK_BYTES else None
    if matches(indexed):
        return indexed
    # Native literal search over bounded windows also handles old, copied,
    # forked, or still-unindexed rollouts. Check each candidate at a line start.
    right = len(view)
    marker = b'"type":"event_msg","payload":{"type":"'
    while right:
        left = max(0, right - CHUNK_BYTES)
        block = view[left:min(len(view), right + len(marker))]
        at = block.rfind(marker)
        while at >= 0:
            absolute = left + at
            offset = view.rfind(b"\n", max(0, absolute - 256), absolute) + 1
            if absolute < right and matches(offset):
                return offset
            at = block.rfind(marker, 0, at)
        right = left
    return None


def timing_row(view, start, end):
    head = view[start:min(end, start + 1024)]
    match = INTEREST.match(head)
    if not match:
        return None
    header = match[0]
    if header.endswith(b'"item_completed"'):
        kind = re.search(rb',"item":\{"type":"([^"]+)"', head)
        if kind and kind[1] not in (b"UserMessage", b"CommandExecution", b"McpToolCall", b"Extension"):
            return None
    if end - start > 65536:
        # The call id precedes the large opaque body on Codex tool records.
        # Output matching uses only its first 1024 decoded characters.
        fields = ()
        if header.endswith((b'"custom_tool_call_output"', b'"function_call_output"')):
            fields = (b',"output":"',)
        elif header.endswith(b'"custom_tool_call"'):
            fields = (b',"input":"',)
        for field in fields:
            pos = head.find(field)
            if pos < 0 or b'"call_id":' not in head[:pos]:
                continue
            prefix = head[:pos]
            if field == b',"output":"':
                cut = start + pos + len(field)
                sample = view[cut:min(end, cut + 16384)]
                # A cut may split a UTF-8 codepoint or a JSON escape.
                for trim in range(13):
                    try:
                        value = json.loads(b'"' + sample[:len(sample) - trim] + b'"')
                        break
                    except ValueError:
                        pass
                else:
                    break
                prefix += b',"output":' + json.dumps(value[:1024]).encode()
            return json.loads(prefix + b'}}')
    return json.loads(view[start:end])


def completed_turn(path, wanted):
    """Read timing records up to the exact terminal event, even if a later turn has started."""
    with open(path, "rb") as stream, mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as view:
        start = turn_boundary(view, path, wanted)
        if start is None:
            return None
        meta = json.loads(view[:view.find(b"\n")])["payload"]
        rows = []
        while start < len(view):
            end = view.find(b"\n", start)
            if end < 0:
                break
            row = timing_row(view, start, end)
            start = end + 1
            if row is None:
                continue
            payload = row["payload"]
            kind = payload.get("type")
            if rows and kind in TURN_STARTED:
                break
            if kind in OUTPUTS and isinstance(payload.get("output"), str):
                payload["output"] = payload["output"][:1024]
            if kind == "custom_tool_call":
                payload.pop("input", None)
            if kind == "item_completed":
                for key in ("aggregated_output", "result", "parsed_cmd", "stdout", "stderr"):
                    payload["item"].pop(key, None)
            if kind in TURN_ENDED:
                if kind == "turn_aborted" or payload.get("turn_id") != wanted:
                    break
                payload.pop("last_agent_message", None)
                rows.append(row)
                return meta, rows
            rows.append(row)
    return None


def commands(script):
    """Yield shell word lists without treating quoted text or heredocs as code."""
    words = []
    position = 0
    heredocs = []
    while match := SHELL_TOKEN.search(script, position):
        position = match.end()
        token = match.group()
        if match.lastgroup == "here":
            heredocs.append(match.group(2))
        elif match.lastgroup == "comment" and (not words or script[match.start()-1].isspace()):
            continue
        elif match.lastgroup == "split":
            if words:
                yield words
                words = []
            if token.endswith("\n"):
                for delimiter in heredocs:
                    end = re.search(rf"(?m)^\t*{re.escape(delimiter)}\r?$", script[position:])
                    position += end.end() if end else len(script) - position
                heredocs.clear()
        elif match.lastgroup != "escape" or not token.endswith("\n"):
            value = token[1:-1] if match.lastgroup == "quote" else token
            # Join lexical pieces of the same shell word, including Windows paths.
            if words and match.start() == previous_end:
                words[-1] += value
            else:
                words.append(value)
        previous_end = match.end()
    if words:
        yield words


def cmd_name(value):
    return value.replace("\\", "/").rsplit("/", 1)[-1].lower().removesuffix(".exe")


def command_segments(command):
    if isinstance(command, list):
        if not command:
            return ()
        launcher = cmd_name(command[0])
        for index, arg in enumerate(command[1:], 1):
            if (launcher in {"powershell", "pwsh"} and arg.lower() in {"-command", "-c"}
                    or launcher in {"sh", "bash", "zsh", "dash", "fish"} and arg in {"-c", "-lc"}
                    or launcher == "cmd" and arg.lower() in {"/c", "/k"}):
                return commands(" ".join(command[index + 1:]))
        return (command,)
    return commands(command)


def command_kind(command):
    """Classify only fully passive invocations (plus shell setup/sinks)."""
    kinds = set()
    for words in command_segments(command):
        while words and (re.fullmatch(r"[A-Za-z_][\w:]*=.*", words[0]) or words[0] in {"command", "exec", "env", "time", "nohup"}):
            words = words[1:]
        if not words:
            continue
        program = cmd_name(words[0])
        if program == "timeout" and len(words) >= 3 and re.fullmatch(r"\d+(?:\.\d+)?[smhd]?", words[1]):
            words = words[2:]
            program = cmd_name(words[0])
        args = [word.lower() for word in words[1:]]
        if program in {"cd", "set-location", "pushd", "popd", "tee", "tee-object"}:
            continue
        if program in TIMER_TOOLS or (program == "timeout" and args and args[0] == "/t"):
            kinds.add("timer")
        elif (program == "gh" and (args[:2] == ["run", "watch"]
                                  or args[:2] == ["pr", "checks"] and "--watch" in args[2:])
              or (program in {"tail", "journalctl"} or program in
                  {"docker", "podman", "kubectl", "vercel", "railway", "render", "fly", "flyctl"}
                  and args[:1] == ["logs"])
              and any(arg in {"--follow", "-f"} or arg.startswith("--follow=") for arg in args)
              or program in {"get-content", "gc", "cat", "type"} and "-wait" in args
              or program == "az" and args[:3] == ["webapp", "log", "tail"]):
            kinds.add("watch")
        else:
            return None
    return "watch" if "watch" in kinds else "timer" if kinds else None


def tool_kind(name, args):
    if name in USER_TOOLS:
        return "user"
    if name in TIMER_TOOLS:
        return "timer"
    if name in IDLE_TOOLS or (name == "wait" and "ids" in args):
        return "idle"
    if name in WATCH_TOOLS:
        return "watch"
    if name in {"exec_command", "shell_command", "shell", "bash", "powershell", "terminal.exec"}:
        raw = args.get("cmd", args.get("command"))
        return command_kind(raw) if isinstance(raw, (str, list)) else None
    return None


def union(spans):
    result = []
    for left, right in sorted(spans):
        if left >= right:
            continue
        if result and left <= result[-1][1]:
            result[-1] = (result[-1][0], max(right, result[-1][1]))
        else:
            result.append((left, right))
    return result


def overlap(spans, left, right):
    # Disjoint intervals are sorted by start. Include the preceding interval if it crosses left.
    first = max(0, bisect_left(spans, (left,)) - 1)
    seconds = 0
    for index in range(first, len(spans)):
        a, b = spans[index]
        if a >= right:
            break
        seconds += max(0, min(b, right) - max(a, left))
    return seconds


def real_prompt(content):
    if isinstance(content, str):
        text = content
    else:
        texts = [part.get("text", "") for part in content if part.get("type") == "text"]
        if not texts:
            return bool(content)
        text = "\n".join(texts)
    return bool(text.strip()) and not text.lstrip().lower().startswith((
        "<system-reminder", "<hook_prompt", "<hook-prompt", "<environment_context",
        "<subagent_notification", "<queued_continuation", "<turn_continuation",
    ))


def metrics(meta, rows, now=None):
    """Reduce persisted lifecycle/tool records to one turn's timing."""
    started = rows[0]["payload"]
    turn_id = started["turn_id"]
    attribution = started.get("turn_attribution") or {}
    interactive = (meta.get("source") in ("cli", "vscode")
                   and meta.get("thread_source") in (None, "user", "agent_created_thread")
                   and attribution.get("turn_trigger") in USER_TRIGGERS
                   and not attribution.get("parent_turn_id")
                   and not attribution.get("initiating_agent_path"))
    start = None
    end = stamp(rows[-1]["timestamp"]) if now is None else now
    pending, sessions, calls, steps = {}, {}, [], []
    for row in rows[1:]:
        if row["type"] not in {"event_msg", "response_item", "token_usage_record"}:
            continue
        p = row["payload"]
        kind = p.get("type")
        timestamp = stamp(row["timestamp"])
        if p.get("turn_id", turn_id) != turn_id:
            continue
        if row["type"] == "token_usage_record":
            steps.append(timestamp)
        elif kind in TURN_ENDED:
            end = min(end, timestamp)
            break
        elif kind in TURN_STARTED:
            break
        elif kind == "item_completed":
            item = p["item"]
            item_type = item["type"]
            left = (p.get("started_at_ms") or timestamp * 1000) / 1000
            right = (p.get("completed_at_ms") or timestamp * 1000) / 1000
            if item_type == "UserMessage" and real_prompt(item["content"]):
                start = right
            elif item_type == "CommandExecution":
                calls.append((left, right, "shell", command_kind(item["command"]), True, None))
            elif item_type == "McpToolCall":
                name = item["tool"].lower()
                calls.append((left, right, name, tool_kind(name, item.get("arguments") or {}), True, None))
            elif item_type == "Extension" and item.get("kind") == "clock.sleep":
                calls.append((left, right, "sleep", "timer", True, None))
        elif kind == "user_message" and real_prompt(p["message"]):
            start = timestamp
        elif kind in CALLS and p.get("call_id"):
            name = p["name"].lower()
            raw = p.get("arguments", "")
            try:
                args = json.loads(raw) if raw else {}
            except ValueError:
                args = {}
            args = args if isinstance(args, dict) else {}
            passive = tool_kind(name, args)
            if name == "write_stdin":
                passive = sessions.get(str(args.get("session_id")))
            pending[p["call_id"]] = (timestamp, name, passive)
        elif kind in OUTPUTS and (call := pending.pop(p.get("call_id"), None)):
            left, name, passive = call
            calls.append((left, timestamp, name, passive, False, p.get("call_id")))
            output = p.get("output")
            if passive and name != "write_stdin" and isinstance(output, str):
                if match := SESSION_ID.search(output[:1024]):
                    sessions[match.group(1)] = passive

    lower = start if start is not None else stamp(rows[0]["timestamp"])
    lower = min(lower, end)
    # Prefer native timed records over corresponding model-visible wrappers;
    # the latter may encompass streaming arguments and delivery overhead.
    native = sorted((a, b, name) for a, b, name, _, exact, _ in calls if exact)
    native_starts = [start for start, _, _ in native]
    passive = {kind: [] for kind in ("user", "timer", "idle", "watch")}
    active_calls = []
    count = 0
    for left, right, name, wait, exact, _ in calls:
        if right <= lower or left >= end:
            continue
        if not exact:
            first = bisect_left(native_starts, left - .25)
            last = bisect_right(native_starts, right + .25)
            if any(b <= right + .25 and
                   (name == label or name in {"exec", "exec_command", "shell_command", "shell"})
                   for _, b, label in native[first:last]):
                continue
        left, right = max(lower, left), min(end, right)
        count += 1
        if wait:
            passive[wait].append((left, right))
        else:
            active_calls.append((left, right, name))
    passive["user"].extend((max(lower, start_at), end)
                           for start_at, _, wait in pending.values() if wait == "user")
    waits = union(span for spans in passive.values() for span in spans)
    active_s = max(0, end - lower - overlap(waits, lower, end))
    active_spans = union((a, b) for a, b, _ in active_calls)
    tool_s = sum(b - a - overlap(waits, a, b) for a, b in active_spans)
    durations = sorted(((b - a - overlap(waits, a, b), name)
                        for a, b, name in active_calls if name not in FILE_TOOLS), reverse=True)
    # Token usage records close a sampling step. Residual wall time is an
    # approximation of model-step latency, including harness overhead.
    busy = union(waits + active_spans)
    steps = sorted(set(t for t in steps if lower < t <= end))
    latencies = sorted(b - a - overlap(busy, a, b)
                       for a, b in zip([lower, *steps], steps))
    n = len(latencies)
    median = (latencies[n // 2] + latencies[(n - 1) // 2]) / 2 if n else 0
    result = dict(
        active_s=active_s, user_wait_s=overlap(union(passive["user"]), lower, end),
        timer_wait_s=overlap(union(passive["timer"]), lower, end),
        idle_wait_s=overlap(union(passive["idle"]), lower, end),
        watch_wait_s=overlap(union(passive["watch"]), lower, end),
        passive_s=end - lower - active_s, tool_s=tool_s,
        model_thinking_s=max(0, active_s - tool_s),
        max_tool_s=durations[0][0] if durations else 0, tool_calls=count,
        median_step_latency_s=median, model_steps=n,
        slow_tools=[{"name": name[:32], "s": round(seconds, 3)}
                    for seconds, name in durations[:3] if seconds >= 15],
        interactive=interactive and start is not None,
        turn_id=turn_id,
    )
    return result


def gate(data, min_active_seconds):
    if data["active_s"] < min_active_seconds:
        return "under_threshold"
    if not data["interactive"]:
        return "non_interactive"
    if data["max_tool_s"] < min(30, min_active_seconds / 20) and data["timer_wait_s"] < min(60, min_active_seconds / 10):
        return "thinking_only"
    if data["median_step_latency_s"] >= 45:
        return "provider_latency"
    return None


if __name__ == "__main__":
    path, turn_id, seconds = sys.argv[1:]
    turn = completed_turn(path, turn_id)
    if turn:
        data = metrics(*turn)
        if gate(data, int(seconds)) is None:
            # Summaries have bounded size. The worker can inspect the source turn if needed.
            print(json.dumps({key: data[key] for key in (
                "active_s", "tool_s", "tool_calls", "passive_s", "median_step_latency_s", "slow_tools"
            )}))
