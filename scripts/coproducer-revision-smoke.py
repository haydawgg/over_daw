"""Deterministic MCP client for the revise harness. No model calls or approvals."""
import json
import subprocess
import sys
from pathlib import Path


def main(config):
    server = json.loads(Path(config).read_text(encoding="utf-8"))["mcpServers"]["overdaw"]
    with subprocess.Popen([server["command"], *server["args"]], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, text=True, encoding="utf-8") as process:
        request_id = 0

        def request(method, **params):
            nonlocal request_id
            request_id += 1
            message = dict(jsonrpc="2.0", id=request_id, method=method, params=params)
            process.stdin.write(json.dumps(message) + "\n")
            process.stdin.flush()
            response = json.loads(process.stdout.readline())
            assert response["id"] == request_id and "result" in response, response
            return response["result"]

        def call(name, **args):
            result = request("tools/call", name=name, arguments=args)
            assert not result.get("isError"), result
            return json.loads(result["content"][0]["text"])

        request("initialize")
        context = call("get_overdaw_context")
        assert context["host"] == "headless" and not context["access"]["can_compare"]
        first, second = call("list_sections")
        brief = call("plan_arrangement", marker_id=second["marker_id"],
                     compare_to=first["marker_id"], goal="lift")["brief"]
        assert not brief["incomplete"]
        tracks = {row["name"]: row for row in brief["tracks"]}
        backing = tracks["Backing"]
        start, end = backing["clips"][0]["range_ticks"]
        locks = dict(track_ids=[tracks[name]["track_id"] for name in ("Vocal", "Hook")],
                     ranges=[[first["start_tick"], first["end_tick"]]])
        ids = []
        for velocity in (86, 94):
            edit = {"track": backing["track_id"], "clip_id": backing["clips"][0]["clip_id"],
                    "all": True, "velocity": velocity}
            choice = call("batch", dry_run=True, keep_previous=True, preserve=locks,
                          description=f"Raise the backing at bar two to velocity {velocity}.",
                          actions=[dict(tool="edit_midi_notes", args=edit)])
            ids.append(choice["preview_id"])
        feedback = call("get_preview_status")
        assert "gentler" in feedback["musician_feedback"]
        child = call("revise_dynamics", preview_id=ids[1], track=backing["track_id"],
                     start_tick=start, end_tick=end, velocity_delta=-3)
        assert child["parent_preview_id"] == ids[1]
        ids.append(child["preview_id"])
        assert [p["preview_id"] for p in call("get_preview_status")["previews"]] == ids
        process.stdin.close()
        assert process.wait(timeout=15) == 0
    print("Three staged options checked. No audio audition or commit.")


if __name__ == "__main__":
    main(sys.argv[1])
