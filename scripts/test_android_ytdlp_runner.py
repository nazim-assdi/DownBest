#!/usr/bin/env python3
"""Offline regression checks for the Android yt-dlp runner.

The CI job extracts the exact yt-dlp wheel that is bundled into the APK, then
runs these checks on the host Python. No network access or Android device is
needed for these API-contract tests.
"""
from __future__ import annotations

import importlib.util
import pathlib
import sys
import tempfile
import zipfile


def main() -> None:
    if len(sys.argv) != 3:
        raise SystemExit("usage: test_android_ytdlp_runner.py <yt-dlp-wheel> <runner.py>")

    wheel_path = pathlib.Path(sys.argv[1])
    runner_path = pathlib.Path(sys.argv[2])
    if not wheel_path.is_file() or not runner_path.is_file():
        raise SystemExit("The Android yt-dlp wheel or runner source is missing.")

    with tempfile.TemporaryDirectory(prefix="downbest-ytdlp-test-") as temp:
        package_root = pathlib.Path(temp)
        with zipfile.ZipFile(wheel_path) as wheel:
            wheel.extractall(package_root)
        sys.path.insert(0, str(package_root))

        spec = importlib.util.spec_from_file_location("downbest_ytdlp_runner", runner_path)
        if spec is None or spec.loader is None:
            raise SystemExit("Could not load the Android yt-dlp runner.")
        runner = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(runner)

        from yt_dlp.networking.impersonate import ImpersonateTarget

        chrome = ImpersonateTarget("chrome", "151", "windows", "10")
        firefox = ImpersonateTarget("firefox", "153", "windows", "10")

        # yt-dlp's Python API checks handler targets before parsing CLI-style
        # strings. Passing "chrome" caused AssertionError in
        # ImpersonateRequestHandler.is_supported_target(); the API requires an
        # ImpersonateTarget instance.
        runner._available_impersonate_targets = lambda: [
            (chrome, "curl_cffi"),
            (firefox, "curl_cffi"),
        ]
        chrome_options = runner._base_options(impersonate="chrome")
        assert chrome_options.get("impersonate") is chrome
        assert isinstance(chrome_options["impersonate"], ImpersonateTarget)
        firefox_options = runner._base_options(impersonate="firefox")
        assert firefox_options.get("impersonate") is firefox
        assert isinstance(firefox_options["impersonate"], ImpersonateTarget)

        # If Firefox is not part of an Android curl-cffi build, Facebook
        # falls back to a registered Chrome target rather than dropping
        # browser impersonation completely.
        runner._available_impersonate_targets = lambda: [(chrome, "curl_cffi")]
        assert runner._select_impersonate_target("firefox") is chrome

        # If the Android curl-cffi adapter is absent or its native library fails
        # to load, the runner must omit impersonation and continue with yt-dlp's
        # regular networking instead of failing in YoutubeDL.__init__.
        runner._available_impersonate_targets = lambda: []
        fallback_options = runner._base_options(impersonate="chrome")
        assert "impersonate" not in fallback_options

        # An unavailable Facebook format must not fail when an alternate
        # representation exists. Preserve the exact/quality choice first.
        assert runner._with_compatible_format_fallback(
            "best[ext=mp4][acodec!=none]/best[acodec!=none]"
        ) == "best[ext=mp4][acodec!=none]/best[acodec!=none]/best[acodec!=none]/best"
        assert runner._with_compatible_format_fallback("137") == "137/best[acodec!=none]/best"
        assert runner._with_compatible_format_fallback("bestaudio/best") == "bestaudio/best"
        assert runner._with_compatible_format_fallback("bestvideo[height<=720]/bestvideo") == "bestvideo[height<=720]/bestvideo/bestvideo/best"

        # Prefer exact numeric byte counts so ANSI-decorated progress strings
        # cannot suppress the Android callback or hide the YouTube speed.
        percent, eta, line = runner._progress_metrics({
            "downloaded_bytes": 5 * 1024,
            "total_bytes": 10 * 1024,
            "speed": 2 * 1024,
            "eta": 4,
            "_percent_str": chr(27) + "[0;94m99.9%" + chr(27) + "[0m",
        })
        assert percent == 50.0
        assert eta == 4
        assert "of 10.0KiB" in line
        assert "at 2.0KiB/s" in line

        # When byte totals are unavailable, extract a numeric percentage from
        # the display field even when terminal formatting codes are present.
        percent, _, _ = runner._progress_metrics({
            "_percent_str": chr(27) + "[0;92m33.3%" + chr(27) + "[0m",
        })
        assert percent == 33.3

        assert runner._impersonation_for_url("https://www.facebook.com/watch/") == "firefox"
        assert runner._impersonation_for_url("https://m.facebook.com/reel/123") == "firefox"
        assert runner._impersonation_for_url("https://fb.com/watch/?v=123") == "firefox"
        assert runner._impersonation_for_url("https://fb.watch/abc123/") == "firefox"
        assert runner._impersonation_for_url("https://www.reddit.com/r/videos/comments/abc123/") == "chrome"
        assert runner._impersonation_for_url("https://redd.it/abc123") == "chrome"
        assert runner._impersonation_for_url("https://www.youtube.com/watch?v=abc") == "chrome"

        # The Python hook must forward every intermediate sample to the native
        # callback, not only the final 100% state.
        callback_samples = []

        class FakeCallback:
            def onProgressUpdate(self, progress, eta, line):
                callback_samples.append((progress, eta, line))

        class FakeYoutubeDL:
            def __init__(self, options):
                self.options = options
            def __enter__(self):
                return self
            def __exit__(self, *_):
                return False
            def download(self, urls):
                for current in (0, 25, 50, 75, 100):
                    data = {
                        "status": "downloading",
                        "downloaded_bytes": current,
                        "total_bytes": 100,
                        "speed": 10,
                        "eta": 1,
                    }
                    for hook in self.options["progress_hooks"]:
                        hook(data)
                return 0

        original_youtube_dl = runner.YoutubeDL
        try:
            runner.YoutubeDL = FakeYoutubeDL
            assert runner.download(
                "https://www.youtube.com/watch?v=abc",
                "/tmp/video.mp4",
                "best",
                progress_callback=FakeCallback(),
            ) == "OK"
        finally:
            runner.YoutubeDL = original_youtube_dl
        assert [sample[0] for sample in callback_samples] == [0, 25, 50, 75, 100]
        assert len(callback_samples) == 5

        print("Android yt-dlp runner regression checks passed: progress callbacks, browser targets and safe fallbacks.")


if __name__ == "__main__":
    main()
