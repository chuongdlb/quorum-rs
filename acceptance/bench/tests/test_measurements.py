import os
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "lib"))
import common  # noqa: E402


class MeasurementParsing(unittest.TestCase):
    def test_proc_loadavg(self):
        self.assertEqual(common.parse_loadavg("0.52 0.61 0.74 2/345 12345\n"), [0.52, 0.61, 0.74])

    def test_sysctl_loadavg(self):
        self.assertEqual(common.parse_loadavg("{1.25 2.50 3.75}"), [1.25, 2.50, 3.75])

    def test_loadavg_reads_proc_on_linux(self):
        if not os.path.exists("/proc/loadavg"):
            self.skipTest("no /proc/loadavg")
        v = common.loadavg()
        self.assertIsNotNone(v)
        self.assertEqual(len(v), 3)
        self.assertTrue(all(x >= 0 for x in v))

    def test_gnu_time_units_and_wall_formats(self):
        samples = [
            ("\tUser time (seconds): 1.25\n\tSystem time (seconds): 0.50\n\tElapsed (wall clock) time (h:mm:ss or m:ss): 1:05.75\n\tMaximum resident set size (kbytes): 2048\n\tExit status: 0\n", 2.0 + 63.75),
            ("\tUser time (seconds): 0.10\n\tSystem time (seconds): 0.20\n\tElapsed (wall clock) time (h:mm:ss or m:ss): 1:02:03\n\tMaximum resident set size (kbytes): 512\n\tExit status: 7\n", 3723.0),
        ]
        for text, wall in samples:
            with tempfile.NamedTemporaryFile("w", delete=False) as f:
                f.write(text)
                path = f.name
            try:
                r = common.parse_gnu_time(path)
            finally:
                os.unlink(path)
            self.assertAlmostEqual(r["wall_s"], wall)
            self.assertEqual(r["max_rss_bytes"] % 1024, 0, "GNU time RSS is in kbytes, converted to bytes")
            self.assertIn("user_s", r)
            self.assertIn("sys_s", r)
        self.assertEqual(r["max_rss_bytes"], 512 * 1024, "RSS kbytes must be multiplied by 1024")
        self.assertEqual(r["time_reported_status"], 7)

    def test_gnu_time_signal_line_is_not_success(self):
        text = ("Command terminated by signal 11\n"
                "\tCommand being timed: \"bash -c kill -SEGV $$\"\n"
                "\tUser time (seconds): 0.00\n"
                "\tSystem time (seconds): 0.00\n"
                "\tElapsed (wall clock) time (h:mm:ss or m:ss): 0:00.05\n"
                "\tMaximum resident set size (kbytes): 3992\n"
                "\tExit status: 0\n")
        with tempfile.NamedTemporaryFile("w", delete=False) as f:
            f.write(text)
            path = f.name
        try:
            r = common.parse_gnu_time(path)
        finally:
            os.unlink(path)
        self.assertEqual(r["terminated_by_signal"], 11)
        self.assertEqual(r["time_reported_status"], 0)
        self.assertEqual(r["max_rss_bytes"], 3992 * 1024)

    def test_timed_signal_crash_is_not_exit_zero(self):
        with tempfile.TemporaryDirectory() as d:
            t = common.Timed("crash", [sys.executable, "-c", "import os, signal; os.kill(os.getpid(), signal.SIGSEGV)"], d)
            r = t.wait(timeout=60)
        self.assertNotEqual(r["exit_code"], 0, "a SIGSEGV child must not be recorded as exit_code 0")
        if sys.platform.startswith("linux"):
            self.assertEqual(r["exit_code"], 128 + 11)
            self.assertEqual(r.get("terminated_by_signal"), 11)
        else:
            self.assertIn(r["exit_code"], (139, -11))

    def test_macos_time_parser_still_works(self):
        text = "        0.05 real         0.02 user         0.01 sys\n          1234567  maximum resident set size\n          987654  peak memory footprint\n         424242  instructions retired\n"
        with tempfile.NamedTemporaryFile("w", delete=False) as f:
            f.write(text)
            path = f.name
        try:
            r = common.parse_time_l(path)
        finally:
            os.unlink(path)
        self.assertEqual(r["wall_s"], 0.05)
        self.assertEqual(r["user_s"], 0.02)
        self.assertEqual(r["sys_s"], 0.01)
        self.assertEqual(r["max_rss_bytes"], 1234567)
        self.assertEqual(r["instructions"], 424242)

    def test_timed_measures_a_child_on_this_platform(self):
        with tempfile.TemporaryDirectory() as d:
            t = common.Timed("probe", [sys.executable, "-c", "import time; time.sleep(0.1); print(sum(range(200000)))"], d)
            r = t.wait(timeout=60)
        self.assertEqual(r["exit_code"], 0)
        self.assertGreaterEqual(r["user_s"], 0.0)
        self.assertGreaterEqual(r["sys_s"], 0.0)
        self.assertGreater(r["wall_s"], 0.0)
        self.assertGreater(r["max_rss_bytes"], 0, "peak RSS must be measured (bytes; GNU time KB converted)")


if __name__ == "__main__":
    unittest.main()
