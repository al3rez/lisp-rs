"""Synthetic verdict tests. These fixtures never go through the release CLI."""
from contextlib import redirect_stdout, redirect_stderr
from datetime import datetime, timezone
import io
import json
import unittest
from unittest.mock import patch

import soak_check as gate

START = 1_700_000_000
SHA = "a" * 64


def utc(seconds):
    return datetime.fromtimestamp(START + seconds, timezone.utc).isoformat()


def stream():
    requests = 3
    for cycle in range(1, 577):
        requests += 11 + (2 if cycle % 2 == 0 else 0)
        if cycle > 1:
            requests += 3 * 296
            if cycle % 12 == 1:
                requests += 2
        yield dict(event="checkpoint", supervised=True, sha256=SHA, elapsed_s=(cycle - 1) * 300 + 1,
                   cycles=cycle, refunds=cycle // 2, requests=requests, base_version=cycle + 1,
                   restarts=(cycle - 1) // 12, backups=cycle // 12 + 1)
    yield dict(event="pass", supervised=True, sha256=SHA, elapsed_s=172802, requests=requests + 890,
               cycles=576, refunds=288, base_version=577, restarts=47, backups=50)


class GateTests(unittest.TestCase):
    def setUp(self):
        self.rows = list(stream())
        self.state = dict(Status="exited", Running=False, ExitCode=0, OOMKilled=False, Error="",
                          Dead=False, Restarting=False, StartedAt=utc(0), FinishedAt=utc(172804))
        self.info = dict(State=self.state, Id="fixture", Config={"Labels":{"lisp.revision":"fixture"}}, RestartCount=0)

    def verdict(self):
        lines = [f"{utc(r['elapsed_s'] + 1)} {json.dumps(r)}" for r in self.rows]
        with redirect_stdout(io.StringIO()):
            return gate.check(self.info, lines, SHA)

    def test_complete_history(self):
        self.assertEqual(self.verdict(), 0)

    def test_docker_timestamp_precision(self):
        self.assertEqual(gate.timestamp("2026-12-19T01:39:48.59143409Z"),
                         gate.timestamp("2026-12-19T01:39:48.591434000Z"))

    def test_last_line_is_insufficient(self):
        self.rows = [dict(self.rows[-1], requests=0, cycles=2, restarts=1, base_version=3, refunds=1, backups=2)]
        with self.assertRaises(ValueError):
            self.verdict()

    def test_missing_duplicate_or_partial(self):
        rows = self.rows
        for self.rows in ([], rows[1:], rows[:-1], rows[:12] + rows[13:], rows[:8] + rows[7:], rows + rows[-1:]):
            with self.assertRaises(ValueError):
                self.verdict()

    def test_each_checkpoint_is_verified(self):
        for key, value in dict(event="pass", supervised=False, sha256="b"*64, requests=0, cycles=13, refunds=0,
                               restarts=1, backups=1, base_version=1, elapsed_s=3999).items():
            with self.subTest(field=key), patch.dict(self.rows[11], {key:value}), self.assertRaises(ValueError):
                self.verdict()

    def test_stalled_read_loop(self):
        self.rows[1]["requests"] = self.rows[0]["requests"] + 13
        with self.assertRaisesRegex(ValueError, "request"):
            self.verdict()

    def test_impossible_and_insufficient_read_rates(self):
        for index, count in ((0, 17), (1, 14 + 13 + 301 * 3)):
            with patch.dict(self.rows[index], requests=count), self.assertRaisesRegex(ValueError, "request"):
                self.verdict()
        for i, row in enumerate(self.rows):
            row["requests"] -= i * 295 * 3
        with self.assertRaisesRegex(ValueError, "background traffic"):
            self.verdict()

    def test_last_reopen_and_backup_are_required(self):
        for key, value in dict(backups=49, requests=self.rows[-2]["requests"], elapsed_s=172799).items():
            with self.subTest(field=key), patch.dict(self.rows[-1], {key:value}), self.assertRaises(ValueError):
                self.verdict()

    def test_deadline_boundary(self):
        with patch.dict(self.rows[-1], restarts=48, requests=self.rows[-1]["requests"] + 2):
            with self.assertRaisesRegex(ValueError, "restart"):
                self.verdict()
        self.rows[-2]["elapsed_s"] = 172801
        with self.assertRaisesRegex(ValueError, "request"):
            self.verdict()
        self.rows[-1]["requests"] = self.rows[-2]["requests"] + 2
        self.assertEqual(self.verdict(), 0)

    def test_final_partial_batch(self):
        self.rows.pop(-2)
        self.rows[-2]["elapsed_s"] += 10
        self.rows[-1].update(cycles=575, refunds=287, base_version=576, backups=49,
                             requests=self.rows[-2]["requests"] + 890)
        self.assertEqual(self.verdict(), 0)

    def test_bad_process_outcome(self):
        for key, value in dict(ExitCode=1, OOMKilled=True, Status="dead", FinishedAt=utc(300)).items():
            with self.subTest(field=key), patch.dict(self.state, {key:value}), self.assertRaises(ValueError):
                self.verdict()
        self.info["RestartCount"] = 1
        with self.assertRaises(ValueError):
            self.verdict()

    def test_running_never_passes_even_with_final_line(self):
        self.state.update(Status="running", Running=True)
        with patch("time.time", return_value=START + 172803):
            self.assertEqual(self.verdict(), 2)
        self.rows = self.rows[:1]
        with redirect_stderr(io.StringIO()) as errors, patch("time.time", return_value=START + 1000):
            self.assertEqual(self.verdict(), 2)
            self.assertIn("overdue", errors.getvalue())


if __name__ == "__main__":
    unittest.main()
