#!/usr/bin/env python3
"""Native Claude install/health/uninstall fixture; macOS only, no model or network."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]
SERVER = "plugin:redisctl-mcp:redisctl"


def snapshot(directory):
    return {
        str(path.relative_to(directory)): hashlib.sha256(path.read_bytes()).hexdigest()
        for path in directory.rglob("*") if path.is_file()
    }


def assert_mcp_health(output, source, *, missing_binary):
    prefix = f"{SERVER}: "
    rows = [line.removeprefix(prefix) for line in output.splitlines() if line.startswith(prefix)]
    assert len(rows) == 1, "Expected one installed redisctl MCP health row"
    # Split after the known policy path so spaces and dashes in it stay intact.
    before_policy, policy_path, after_policy = rows[0].partition(str(source / "read-only.toml"))
    remaining_args, separator, health = after_policy.partition(" - ")
    assert policy_path and separator, "Expected the installed policy path and health status"
    assert before_policy.startswith("redisctl-mcp "), "Expected the installed redisctl-mcp command"
    assert "--read-only=true" in (before_policy + remaining_args).split()

    status, _, diagnostic = health.partition(" — ")
    if missing_binary:
        assert status in {"✘ Failed to connect", "✗ Failed to connect", "Failed to connect"}, (
            "Expected redisctl MCP health status: Failed to connect"
        )
        reason = "ENOENT: Executable not found in $PATH: "
        assert diagnostic.startswith(reason) and diagnostic.removeprefix(reason).strip(), (
            "Expected redisctl MCP executable lookup failure"
        )
    else:
        assert status in {"✓ Connected", "✔ Connected", "Connected"}, (
            "Expected redisctl MCP health status: Connected"
        )


def inspect(binary=None):
    if sys.platform != "darwin":
        raise RuntimeError("Native Claude fixture isolation is verified only on macOS")
    if binary is not None:
        binary = binary.resolve(strict=True)
        if binary.name != "redisctl-mcp" or not binary.is_file():
            raise ValueError("Provide the already-built redisctl-mcp executable")
    executable = shutil.which("claude")
    if executable is None:
        raise RuntimeError("Claude Code CLI is required")
    claude = str(Path(executable).resolve(strict=True))
    with tempfile.TemporaryDirectory(prefix="redisctl Claude install ") as directory:
        # sandbox-exec subpath rules need canonical /private paths on macOS.
        fixture = Path(directory).resolve()
        marketplace = fixture / "marketplace with spaces"
        package = marketplace / "redisctl-mcp"
        shutil.copytree(ROOT / "plugins/redisctl-mcp", package)
        (marketplace / ".claude-plugin").mkdir()
        shutil.copyfile(ROOT / "plugins/.claude-plugin/marketplace.json",
                        marketplace / ".claude-plugin/marketplace.json")
        original = snapshot(marketplace)
        env = {key: os.environ[key] for key in ("LANG",) if key in os.environ}
        env["TMPDIR"] = str(fixture)
        if binary is None:
            empty_path = fixture / "empty bin"
            empty_path.mkdir()
            env["PATH"] = str(empty_path)
        else:
            env["PATH"] = str(binary.parent) + os.pathsep + os.environ.get("PATH", os.defpath)
        env["CLAUDE_CONFIG_DIR"] = str(fixture / "claude state")
        env["XDG_CONFIG_HOME"] = str(fixture / "xdg")
        blocked = [
            Path.home() / ".claude", Path.home() / ".claude.json", Path.home() / ".codex",
            Path.home() / ".config/redisctl",
            Path.home() / "Library/Application Support/com.redis.redisctl",
            Path.home() / "Library/Keychains",
        ]
        denied = " ".join(f"(subpath {json.dumps(str(path))})" for path in blocked)
        policy = (
            "(version 1) (allow default) (deny network*) "
            f"(deny file-read* {denied}) (deny file-write*) "
            f"(allow file-write* (subpath {json.dumps(str(fixture))})) "
            '(deny process-exec (literal "/usr/bin/security"))'
        )

        def run(args):
            result = subprocess.run(
                ["/usr/bin/sandbox-exec", "-p", policy, claude, "--bare", *args],
                cwd=fixture, env=env, capture_output=True, text=True, timeout=25,
            )
            if result.returncode != 0:
                # Do not publish stderr/credential-bearing diagnostic chains.
                raise RuntimeError(f"Claude fixture command failed: {args[0]} (exit {result.returncode})")
            return result.stdout

        version = run(["--version"]).strip()
        added = json.loads(run(["plugin", "marketplace", "add", str(marketplace), "--json"]))
        assert added["outcome"] == "ok"
        installed = json.loads(run(["plugin", "install", "redisctl-mcp@redisctl-experimental",
                                   "--scope", "user", "--json"]))
        assert installed["outcome"] == "ok"
        try:
            inventory = json.loads(run(["plugin", "list", "--json"]))
            assert len(inventory) == 1
            entry = inventory[0]
            assert entry["id"] == "redisctl-mcp@redisctl-experimental"
            assert entry["enabled"] is True
            assert set(entry["mcpServers"]) == {"redisctl"}
            assert Path(entry["installPath"]).is_relative_to(fixture)
            # A reported cache label is not evidence of loading a cache copy.
            source = Path(entry.get("readFromFolder", entry["installPath"]))
            assert source.resolve().is_relative_to(fixture)
            details = run(["plugin", "details", "redisctl-mcp@redisctl-experimental"])
            assert "Skills (3)" in details and "MCP servers (1)" in details
            assert all(name in details for name in ("data-explorer", "enterprise-health-check", "redisctl-setup"))
            # No --plugin-dir: the installed registration must drive startup.
            assert_mcp_health(run(["mcp", "list"]), source, missing_binary=binary is None)
        finally:
            run(["plugin", "uninstall", "redisctl-mcp@redisctl-experimental", "--scope", "user"])
        assert json.loads(run(["plugin", "list", "--json"])) == []
        assert snapshot(marketplace) == original
        if binary is None:
            assert not any(empty_path.iterdir()), "The executable search path changed"
        print(json.dumps({
            "client": version, "fixture_install": True,
            "native_mcp_health": "failed_to_connect" if binary is None else "connected",
            "missing_binary": binary is None,
            "skills": 3, "namespaced_server": SERVER,
            "local_source_in_place": source.resolve() == package.resolve(),
            "uninstalled": True, "source_preserved": True, "model_invocations": 0,
            "personal_state_blocked": True, "network_blocked": True,
        }))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--binary", type=Path)
    mode.add_argument("--missing-binary", action="store_true",
                      help="Check installed MCP health with an empty executable search path")
    options = parser.parse_args()
    inspect(options.binary)
