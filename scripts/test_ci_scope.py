import os
import subprocess
import tempfile
import unittest
from pathlib import Path

from ci_scope import BROWSERS, select


class ScopeTests(unittest.TestCase):
    def test_docs_retain_only_the_main_checks(self):
        plan = select(["README.md"])
        self.assertFalse(plan["windows_dependencies"])
        self.assertFalse(plan["native_bindings"])
        self.assertFalse(plan["consumers"])
        self.assertEqual(plan["browser"], [])

    def test_shared_dependency_changes_require_all_checks(self):
        plan = select(["Cargo.lock"])
        self.assertTrue(plan["windows_dependencies"])
        self.assertTrue(plan["native_bindings"])
        self.assertTrue(plan["consumers"])
        self.assertEqual(plan["browser"], list(BROWSERS))

    def test_dependency_script_changes_keep_windows_validation(self):
        self.assertTrue(select(["scripts/release_dependencies.py"])["windows_dependencies"])

    def test_native_ffi_changes_select_native_checks(self):
        plan = select(["crates/app-core-bindings/src/ffi.rs"])
        self.assertTrue(plan["native_bindings"])
        self.assertFalse(plan["consumers"])

    def test_core_payload_changes_check_native_types_and_consumer(self):
        plan = select(["crates/app-core/src/history/model.rs"])
        self.assertTrue(plan["consumers"])
        self.assertTrue(plan["native_bindings"])

    def test_shared_web_components_run_all_browser_suites(self):
        self.assertEqual(select(["crates/web-ui/src/lib.rs"])["browser"], list(BROWSERS))

    def test_shared_geometry_runs_browser_suites(self):
        self.assertEqual(select(["crates/history-geometry/src/lib.rs"])["browser"], list(BROWSERS))

    def test_fixture_change_selects_one_browser_suite(self):
        self.assertEqual(select(["crates/web-ui/examples/sessions.rs"])["browser"], ["sessions"])

    def test_css_selects_every_fixture_that_copies_it(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "scripts").mkdir()
            for suite in ("history", "navigation"):
                (root / f"scripts/build-{suite}.sh").write_text("cp crates/web-ui/assets/history.css out/\n")
            plan = select(["crates/web-ui/assets/history.css"], root=root)
            self.assertEqual(plan["browser"], ["history", "navigation"])

    def test_release_and_integration_runs_are_full(self):
        self.assertEqual(select([], full=True)["browser"], list(BROWSERS))


class CheckScriptTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        scripts = self.root / "scripts"
        scripts.mkdir()
        for name in ("lint.sh", "check.sh", "check-rust-tests.sh"):
            (scripts / name).write_text(Path(__file__).with_name(name).read_text())
        (scripts / "released-dependencies.sh").write_text("true\n")
        for command in ("cargo", "cargo-deny", "python3", "node", "npm"):
            stub = self.root / command
            stub.write_text("""#!/bin/bash
cmd="${0##*/} $*"
if [[ $cmd == "cargo nextest run "* ]]; then
    [[ $4 == */binaries.json && $6 == "${4%/*}/cargo.json" ]] || exit 3
    [[ -f $4 && -f $6 ]] || exit 4
    cmd="cargo nextest run $3 binaries.json $5 cargo.json ${*:7}"
fi
echo "$cmd" >> commands
[[ $cmd != "$FAIL_ON" ]]
""")
            stub.chmod(0o755)

    def check(self, *args, fail_on="", status=0, runner="cargo"):
        log = self.root / "commands"
        log.write_text("")
        env = dict(os.environ, PATH=f"{self.root}{os.pathsep}{os.environ['PATH']}", FAIL_ON=fail_on,
                   IDLE_RUST_TEST_RUNNER=runner)
        run = subprocess.run(["bash", "scripts/check.sh", *args], cwd=self.root, env=env,
                             capture_output=True, text=True, timeout=15)
        self.assertEqual(run.returncode, status, run.stdout + run.stderr)
        return log.read_text().splitlines()

    def test_split_checks_cover_the_full_suite_once(self):
        native = self.check("--native")
        wasm = self.check("--wasm")
        self.assertCountEqual(self.check(), native + wasm)
        self.assertIn("cargo test --workspace --all-features --locked", native)
        self.assertIn("cargo build --workspace --locked", native)
        self.assertFalse(any("wasm32" in command for command in native))
        self.assertEqual(wasm, [
            "cargo clippy -p idle-protocol -p idle-history -p idle-history-graph --lib --all-features --locked --target wasm32-unknown-unknown -- -D warnings",
            "cargo build --locked --target wasm32-unknown-unknown -p idle-protocol -p idle-history -p idle-history-graph",
        ])

    def test_reject_unknown_or_combined_modes(self):
        self.assertEqual(self.check("--unknown", status=2), [])
        self.assertEqual(self.check("--native", "--wasm", status=2), [])

    def test_failure_of_either_target_is_fatal(self):
        self.check("--native", fail_on="cargo build --workspace --locked", status=1)
        for command in self.check("--wasm"):
            self.check("--wasm", fail_on=command, status=1)

    def test_nextest_and_doctests_are_both_required(self):
        commands = [
            "cargo nextest list --workspace --all-features --locked --list-type binaries-only --message-format json",
            "cargo metadata --locked --all-features --format-version 1",
            "cargo nextest run --binaries-metadata binaries.json --cargo-metadata cargo.json --no-fail-fast --test-threads 8",
            "cargo test --workspace --all-features --locked --doc",
        ]
        ordinary = self.check("--native")
        ordinary.remove("cargo test --workspace --all-features --locked")
        self.assertCountEqual(self.check("--native", runner="nextest"), ordinary + commands)
        for index, command in enumerate(commands):
            with self.subTest(command=command):
                attempted = self.check("--native", runner="nextest", fail_on=command, status=1)
                if index < 2:
                    self.assertNotIn(commands[2], attempted)
                else:
                    self.assertIn(commands[2], attempted)
                    self.assertIn(commands[3], attempted)


if __name__ == "__main__":
    unittest.main()
