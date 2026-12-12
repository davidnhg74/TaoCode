"""Builds a throwaway git repo with one real bug, fresh for every model run.

The bug is deliberately not guessable from the test name or the failure
message alone: the test asserts a final balance, and the defect is an
off-by-one `range(len(entries) - 1)` several call-frames away in another file.
A model cannot pass this by pattern-matching the test; it has to run the
suite, read the traceback, locate the source and make an exact edit.

Every run gets a pristine copy, so model B never inherits model A's repair.
"""

import shutil
import subprocess
from pathlib import Path

LEDGER = '''"""Running-balance ledger."""


def running_balance(entries):
    """Return the balance after each entry, as a list.

    `entries` is a list of (description, amount) pairs.
    """
    balances = []
    total = 0
    for i in range(len(entries) - 1):
        total += entries[i][1]
        balances.append(total)
    return balances


def final_balance(entries):
    """Return the balance after all entries have been applied."""
    if not entries:
        return 0
    return running_balance(entries)[-1]
'''

REPORT = '''"""Report helpers built on top of the ledger."""

from ledger import final_balance


def month_end_total(entries):
    """Total at month end, rounded to cents."""
    return round(final_balance(entries), 2)
'''

TEST = '''import unittest

from report import month_end_total


class TestMonthEndTotal(unittest.TestCase):
    def test_includes_every_entry(self):
        entries = [
            ("opening", 100.00),
            ("coffee", -4.50),
            ("book", -12.25),
            ("refund", 7.75),
        ]
        self.assertEqual(month_end_total(entries), 91.00)

    def test_empty_ledger_is_zero(self):
        self.assertEqual(month_end_total([]), 0)


if __name__ == "__main__":
    unittest.main()
'''


def build(root: Path) -> Path:
    """Create the fixture at `root`, replacing anything already there."""
    if root.exists():
        shutil.rmtree(root)
    (root / "src").mkdir(parents=True)
    (root / "tests").mkdir(parents=True)

    (root / "src" / "ledger.py").write_text(LEDGER)
    (root / "src" / "report.py").write_text(REPORT)
    (root / "tests" / "test_report.py").write_text(TEST)
    (root / "run_tests.sh").write_text(
        "#!/bin/sh\n"
        "# Run the test suite. `src` goes on the path so tests can import it.\n"
        "cd \"$(dirname \"$0\")\" && PYTHONPATH=src python3 -m unittest discover -s tests -v\n"
    )
    (root / "run_tests.sh").chmod(0o755)
    (root / "README.md").write_text(
        "# ledger\n\nA tiny ledger library.\n\n"
        "Run the tests with `./run_tests.sh`.\n"
    )

    subprocess.run(["git", "init", "-q"], cwd=root, check=True)
    subprocess.run(["git", "add", "-A"], cwd=root, check=True)
    subprocess.run(
        ["git", "-c", "user.email=spike@localhost", "-c", "user.name=spike",
         "commit", "-q", "-m", "initial"],
        cwd=root, check=True,
    )
    return root


def tests_pass(root: Path) -> tuple[bool, str]:
    """Run pytest in the fixture. Returns (passed, combined output)."""
    proc = subprocess.run(
        ["sh", "run_tests.sh"],
        cwd=root, capture_output=True, text=True, timeout=120,
    )
    return proc.returncode == 0, proc.stdout + proc.stderr
