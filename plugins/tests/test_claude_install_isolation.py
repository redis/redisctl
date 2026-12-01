"""Synthetic first-run checks for the disposable Claude fixture."""

from contextlib import redirect_stdout
import io
import json
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

import inspect_claude as fixture

MISSING_EXECUTABLE = '✘ Failed to connect — ENOENT: Executable not found in $PATH: "stdio"'


def health_row(source, health, server="plugin:redisctl-mcp:redisctl"):
    return (f"{server}: redisctl-mcp --transport stdio --read-only=true "
            f"--policy {source / 'read-only.toml'} --tools cloud,enterprise,database,app - {health}")


class ClaudeInstallIsolationTests(unittest.TestCase):
    def check_missing_binary(self, health, error=None):
        calls = []

        def run(command, *, cwd, env, **kwargs):
            self.assertEqual(command[0], "/usr/bin/sandbox-exec")
            self.assertIn("(deny network*)", command[2])
            self.assertEqual(command[3:5], [str(Path(sys.executable).resolve()), "--bare"])
            self.assertEqual(Path(env["PATH"]), cwd / "empty bin")
            self.assertEqual(list(Path(env["PATH"]).iterdir()), [])
            self.assertEqual(Path(env["CLAUDE_CONFIG_DIR"]).parent, cwd)
            self.assertEqual(set(env) - {"LANG"}, {"PATH", "TMPDIR", "CLAUDE_CONFIG_DIR", "XDG_CONFIG_HOME"})
            args = tuple(command[5:])
            calls.append(args[:2])
            source = cwd / "marketplace with spaces" / "redisctl-mcp"
            outputs = {
                ("--version",): "synthetic Claude",
                ("plugin", "marketplace"): '{"outcome":"ok"}',
                ("plugin", "install"): '{"outcome":"ok"}',
                ("plugin", "list"): json.dumps([] if ("plugin", "uninstall") in calls else [{
                    "id": "redisctl-mcp@redisctl-experimental", "enabled": True,
                    "mcpServers": {"redisctl": {}}, "installPath": str(source),
                }]),
                ("plugin", "details"): "Skills (3) MCP servers (1) data-explorer enterprise-health-check redisctl-setup",
                ("mcp", "list"): (
                    f"{health_row(source, health)}\n"
                    f"{health_row(source, MISSING_EXECUTABLE, server='plugin:redisctl-mcp:other')}\n"
                ),
                ("plugin", "uninstall"): "",
            }
            return subprocess.CompletedProcess(command, 0, stdout=outputs[args[:2]])

        out = io.StringIO()
        with patch.object(fixture.sys, "platform", "darwin"), \
                patch.object(fixture.shutil, "which", return_value=sys.executable), \
                patch.object(fixture.subprocess, "run", side_effect=run), redirect_stdout(out):
            if error is None:
                fixture.inspect()
                self.assertEqual(json.loads(out.getvalue())["native_mcp_health"], "failed_to_connect")
                self.assertEqual(calls[-1], ("plugin", "list"))
            else:
                with self.assertRaisesRegex(AssertionError, error):
                    fixture.inspect()
                self.assertEqual(out.getvalue(), "")
        self.assertEqual(calls.count(("plugin", "uninstall")), 1)

    def test_installed_server_fails_with_empty_executable_path(self):
        self.check_missing_binary(MISSING_EXECUTABLE)

    def test_other_server_failure_cannot_mask_connected_redisctl(self):
        self.check_missing_binary("✓ Connected", "Expected redisctl MCP health status")

    def test_connection_failure_requires_executable_lookup_diagnostic(self):
        for health in ("✘ Failed to connect", "✘ Failed to connect — ENOENT: Policy file missing"):
            with self.subTest(health=health):
                self.check_missing_binary(health, "Expected redisctl MCP executable lookup failure")

    def test_connected_status_comes_before_any_diagnostic(self):
        source = Path("/fixture/marketplace - with spaces")
        for health in ("✓ Connected", "Connected"):
            with self.subTest(health=health):
                fixture.assert_mcp_health(health_row(source, health), source, missing_binary=False)
        row = health_row(source, "✘ Failed to connect — was previously Connected")
        with self.assertRaisesRegex(AssertionError, "Expected redisctl MCP health status: Connected"):
            fixture.assert_mcp_health(row, source, missing_binary=False)

    def test_unrelated_row_cannot_satisfy_missing_binary_check(self):
        source = Path("/fixture/marketplace with spaces")
        row = health_row(source, MISSING_EXECUTABLE, server="plugin:redisctl-mcp:redisctl-other")
        with self.assertRaisesRegex(AssertionError, "Expected one installed redisctl MCP health row"):
            fixture.assert_mcp_health(row, source, missing_binary=True)
