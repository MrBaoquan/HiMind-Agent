"""Real stdio transport experiment. Call through scripts/run-python.ps1.

Uses only the requested checkout binary and an isolated output workspace. No
model, download, production configuration or source mutation.
"""
import argparse
import hashlib
import json
import math
import pathlib
import statistics
import subprocess
import time


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--plugin", required=True)
    parser.add_argument("--output", required=True)
    parser.add_argument("--samples", type=int, default=30)
    args = parser.parse_args()
    binary = pathlib.Path(args.plugin).resolve(strict=True)
    output = pathlib.Path(args.output).resolve()
    output.mkdir(parents=True, exist_ok=True)
    workspace = output / "workspace"
    metadata = workspace / ".himind-media" / "artifacts"
    metadata.mkdir(parents=True, exist_ok=True)
    media = workspace / "sample-20m.bin"
    with media.open("wb") as handle:
        handle.truncate(20 * 1024 * 1024)
    (metadata / "sample.json").write_text(json.dumps({
        "artifact_id": "sample-large", "kind": "video/mp4", "path": media.name,
        "ready": True, "size": media.stat().st_size, "project_id": "bench-project",
    }), encoding="utf-8")
    cases = [
        ("style-list", "media.workbench.style.list", {}, args.samples),
        ("request-over-64k", "media.workbench.style.list", {"description": "x" * (80 * 1024)}, 1),
        ("media-20m", "media.workbench.artifact.read", {"workspace_root": workspace.as_posix(), "artifact_id": "sample-large"}, 3),
    ]
    rows = []
    for name, method, params, count in cases:
        for index in range(count + (3 if count == args.samples else 0)):
            request = (json.dumps({"jsonrpc": "2.0", "id": index + 1, "method": method, "params": params}, separators=(",", ":")) + "\n").encode()
            start = time.perf_counter_ns()
            process = subprocess.run([str(binary)], input=request, capture_output=True, cwd=binary.parent.parent,
                                     timeout=45, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
            elapsed = (time.perf_counter_ns() - start) / 1_000_000
            if count == args.samples and index < 3:
                continue
            try:
                response = json.loads(process.stdout)
                rpc_error = response.get("error")
                state = response.get("result", {}).get("state")
            except (json.JSONDecodeError, AttributeError):
                rpc_error, state = "no JSON response", None
            rows.append({"scenario": name, "iteration": index, "elapsed_ms": elapsed,
                         "request_bytes": len(request), "response_bytes": len(process.stdout),
                         "exit_code": process.returncode, "error": rpc_error, "state": state,
                         "stderr": process.stderr.decode(errors="replace")[:500],
                         "exceeds_default_16m_response": len(process.stdout) > 16 * 1024 * 1024})
    summaries = []
    for name, *_ in cases:
        values = [row for row in rows if row["scenario"] == name]
        samples = sorted(row["elapsed_ms"] for row in values)
        summaries.append({"scenario": name, "samples": len(samples), "p50_ms": statistics.median(samples),
                          "p95_ms": samples[max(0, math.ceil(.95 * len(samples)) - 1)],
                          "errors": sum(bool(row["error"]) for row in values),
                          "response_bytes": [row["response_bytes"] for row in values]})
    report = {"kind": "actual standalone Go plugin; excludes Agent and UI latency", "binary": str(binary),
              "sha256": hashlib.file_digest(binary.open("rb"), "sha256").hexdigest(),
              "summary": summaries, "rows": rows}
    (output / "result.json").write_text(json.dumps(report, indent=2), encoding="utf-8")
    print(json.dumps({"output": str(output), "summary": summaries}, ensure_ascii=False))


if __name__ == "__main__":
    main()
