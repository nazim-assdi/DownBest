"""DownBest's direct Chaquopy runner.

The stock yt-dlp-android wrapper only exposes an exit code and silently ignores
many CLI flags. This module uses yt-dlp's Python API directly so metadata JSON,
JS runtimes, extractor arguments, cookies, progress hooks and curl-cffi
impersonation are actually available on Android.
"""
from __future__ import annotations

import importlib
import json
import os
import re
import sys
import traceback
from urllib.parse import urlsplit
from typing import Any

from yt_dlp import YoutubeDL


def _java_thread_interrupted() -> bool:
    """Return whether the current Chaquopy worker thread was interrupted."""
    try:
        from java.lang import Thread
        return bool(Thread.currentThread().isInterrupted())
    except Exception:
        return False


def _format_bytes(value: Any) -> str:
    if value is None:
        return "0B"
    try:
        number = float(value)
    except (TypeError, ValueError):
        return "0B"
    if number < 0:
        return "0B"
    units = ("B", "KiB", "MiB", "GiB", "TiB")
    for unit in units:
        if number < 1024 or unit == units[-1]:
            return f"{number:.1f}{unit}"
        number /= 1024
    return f"{number:.1f}TiB"


def _impersonation_for_url(url: str) -> str:
    """Choose the browser fingerprint used by the target social-site extractor."""
    try:
        host = (urlsplit(url).hostname or "").lower()
    except Exception:
        host = ""
    if (
        host == "facebook.com"
        or host.endswith(".facebook.com")
        or host == "fb.com"
        or host.endswith(".fb.com")
        or host == "fb.watch"
        or host.endswith(".fb.watch")
        or host == "facebook.watch"
    ):
        return "firefox"
    # Reddit's post/API extractor currently works best with Chrome-style
    # impersonation. Keep Chrome as the safe default for other supported sites.
    return "chrome"


_IMPERSONATE_TARGETS: list[tuple[Any, str]] | None = None
_IMPERSONATE_TARGETS_ERROR = ""


def _available_impersonate_targets() -> list[tuple[Any, str]]:
    """Return targets from yt-dlp's actually registered request handlers.

    Importing curl_cffi alone is not enough: its top-level Python package can
    load while the Android native backend or yt-dlp adapter cannot. Verify the
    complete adapter before passing an impersonate option to YoutubeDL.
    """
    global _IMPERSONATE_TARGETS, _IMPERSONATE_TARGETS_ERROR
    if _IMPERSONATE_TARGETS is not None:
        return _IMPERSONATE_TARGETS

    try:
        # Importing the adapter performs its own dependency/native-library checks
        # and registers CurlCFFIRH only when the complete backend is usable.
        importlib.import_module("yt_dlp.networking._curlcffi")
        with YoutubeDL({"quiet": True, "no_warnings": True}) as probe:
            getter = getattr(probe, "_get_available_impersonate_targets", None)
            if not callable(getter):
                raise RuntimeError("This yt-dlp build cannot report supported impersonation targets.")
            _IMPERSONATE_TARGETS = list(getter())
    except Exception as error:
        _IMPERSONATE_TARGETS = []
        _IMPERSONATE_TARGETS_ERROR = f"{type(error).__name__}: {error}"

    return _IMPERSONATE_TARGETS


def _select_impersonate_target(client: str) -> Any | None:
    targets = [
        target for target, handler in _available_impersonate_targets()
        if handler == "curl_cffi"
    ]
    selected = next(
        (target for target in targets if getattr(target, "client", None) == client),
        None,
    )
    # Keep Facebook's preferred Firefox fingerprint when available. If an
    # Android curl-cffi build only exposes Chrome, use that supported target
    # rather than silently dropping impersonation entirely.
    if selected is None and client == "firefox":
        selected = next(
            (target for target in targets if getattr(target, "client", None) == "chrome"),
            None,
        )
    return selected


def _with_compatible_format_fallback(selector: str) -> str:
    """Keep the requested quality first, then fall back to valid yt-dlp choices.

    Facebook frequently exposes non-MP4 or separately encoded formats. A strict
    MP4+audio selector can therefore match nothing even though the video is
    downloadable. yt-dlp's '/' operator tries each choice in order.
    """
    requested = (selector or "").strip()
    if not requested:
        return "best"

    if requested.startswith("bestaudio"):
        return requested if requested.endswith("/best") else requested + "/bestaudio/best"

    if requested.startswith("bestvideo"):
        # Preserve the user's video-only preference as long as a video-only
        # format exists; allow a combined best format only as the last resort.
        return requested if requested.endswith("/best") else requested + "/bestvideo/best"

    if requested.endswith("/best"):
        return requested

    # Exact format IDs and restrictive quality selectors remain first. If they
    # are absent for this particular Facebook post, select the best available
    # audio+video format, then any available media format.
    return requested + "/best[acodec!=none]/best"


def _base_options(cookie_file: str = "", quickjs_path: str = "",
                 concurrency: int = 8, impersonate: str = "chrome") -> dict[str, Any]:
    options: dict[str, Any] = {
        "quiet": True,
        "no_warnings": True,
        "noplaylist": True,
        # Mobile networks often have variable latency; preserve a useful analysis
        # window before returning a precise timeout to the UI.
        "socket_timeout": 35,
        "retries": 5,
        "fragment_retries": 5,
        "extractor_retries": 3,
        "file_access_retries": 2,
        "concurrent_fragment_downloads": max(1, min(int(concurrency or 8), 16)),
        "buffersize": 1024 * 1024,
        # Keep yt-dlp's resumable .part/fragment files and never overwrite
        # an existing partial output when the app is restarted.
        "continuedl": True,
        "nopart": False,
        "overwrites": False,
        "keep_fragments": True,
        "remote_components": ["ejs:github"],
    }

    if cookie_file and os.path.isfile(cookie_file):
        options["cookiefile"] = cookie_file

    if quickjs_path and os.path.isfile(quickjs_path):
        options["js_runtimes"] = {"quickjs": {"path": quickjs_path}}

    # Only request a browser fingerprint when yt-dlp confirms that its complete
    # curl-cffi request handler is registered and supports this browser. Otherwise
    # keep yt-dlp's default networking instead of crashing in YoutubeDL.__init__.
    target = _select_impersonate_target(impersonate)
    if target is not None:
        options["impersonate"] = target

    return options


def get_capabilities() -> str:
    try:
        import yt_dlp
        try:
            # New yt-dlp releases keep the version in yt_dlp.version, not
            # on the package root as older releases did.
            from yt_dlp.version import __version__ as yt_dlp_version
        except Exception:
            yt_dlp_version = getattr(yt_dlp, "__version__", "unknown")
        yt_dlp_module = getattr(yt_dlp, "__file__", "unknown")
    except Exception as error:
        yt_dlp_version = f"unavailable: {error}"
        yt_dlp_module = "unavailable"
    try:
        import curl_cffi
        curl_version = getattr(curl_cffi, "__version__", "available")
    except Exception as error:
        curl_version = f"unavailable: {error}"
    targets = _available_impersonate_targets()
    return json.dumps({
        "yt_dlp_version": yt_dlp_version,
        "yt_dlp_module": yt_dlp_module,
        "curl_cffi": curl_version,
        "curl_cffi_handler": "available" if targets else "unavailable",
        "curl_cffi_targets": [
            str(target) for target, handler in targets if handler == "curl_cffi"
        ],
        "curl_cffi_handler_error": _IMPERSONATE_TARGETS_ERROR or None,
        "python": sys.version.split()[0],
    }, ensure_ascii=False)


def inspect(url: str, flat_playlist: bool = True,
            cookie_file: str = "", quickjs_path: str = "") -> str:
    options = _base_options(cookie_file, quickjs_path, impersonate=_impersonation_for_url(url))
    if flat_playlist:
        options["extract_flat"] = "in_playlist"
        options["noplaylist"] = False
    else:
        options["noplaylist"] = True

    try:
        with YoutubeDL(options) as downloader:
            info = downloader.extract_info(url, download=False)
            if info is None:
                raise RuntimeError("The media extractor returned no information.")
            return json.dumps(
                downloader.sanitize_info(info),
                ensure_ascii=False,
                separators=(",", ":"),
            )
    except Exception as error:
        # Keep the original exception class and Python traceback. This is
        # especially useful on Android where Java reflection otherwise reduces
        # some yt-dlp failures to a bare "AssertionError".
        try:
            diagnostics = json.loads(get_capabilities())
        except Exception:
            diagnostics = {}
        version = diagnostics.get("yt_dlp_version", "unknown")
        module_path = diagnostics.get("yt_dlp_module", "unknown")
        stack = traceback.format_exc(limit=14)
        raise RuntimeError(
            f"yt-dlp {version} ({module_path}) inspect failed with "
            f"{type(error).__name__}: {error}" + chr(10) + stack
        ) from None


def _progress_metrics(data: dict[str, Any]) -> tuple[float, int, str]:
    """Normalize yt-dlp progress using numeric byte counts before display strings.

    Some extractors decorate _percent_str with terminal colour codes. Parsing
    that display-only value with float() used to throw and silently drop the
    whole progress callback, which hid YouTube transfer speed on Android.
    """
    total = data.get("total_bytes") or data.get("total_bytes_estimate")
    downloaded = data.get("downloaded_bytes")
    percent_value: float | None = None

    try:
        if total is not None and downloaded is not None and float(total) > 0:
            percent_value = float(downloaded) * 100.0 / float(total)
    except (TypeError, ValueError, OverflowError):
        percent_value = None

    if percent_value is None:
        raw_percent = data.get("_percent")
        if raw_percent is None:
            raw_percent = data.get("_percent_str", "0%")
        display_percent = re.sub(r"\x1b\[[0-9;]*m", "", str(raw_percent))
        match = re.search(r"([-+]?[0-9]+(?:[.,][0-9]+)?)", display_percent)
        try:
            percent_value = float(match.group(1).replace(",", ".")) if match else 0.0
        except (TypeError, ValueError, OverflowError):
            percent_value = 0.0

    percent_value = max(0.0, min(100.0, percent_value))
    try:
        eta = max(0, int(float(data.get("eta") or 0)))
    except (TypeError, ValueError, OverflowError):
        eta = 0

    line = f"[download] {percent_value:.1f}%"
    if total is not None:
        line += f" of {_format_bytes(total)}"
    speed = data.get("speed")
    try:
        if speed is not None and float(speed) > 0:
            line += f" at {_format_bytes(speed)}/s"
    except (TypeError, ValueError, OverflowError):
        pass

    return percent_value, eta, line


def download(url: str, output_template: str, format_selector: str,
             concurrency: int = 8, cookie_file: str = "",
             quickjs_path: str = "", progress_callback: Any = None) -> str:
    options = _base_options(cookie_file, quickjs_path, concurrency, _impersonation_for_url(url))
    options["outtmpl"] = output_template
    options["format"] = _with_compatible_format_fallback(format_selector)
    options["noplaylist"] = True
    options["progress_hooks"] = []

    if progress_callback is not None:
        def progress_hook(data: dict[str, Any]) -> None:
            if _java_thread_interrupted():
                raise KeyboardInterrupt("Download cancelled.")
            if data.get("status") != "downloading":
                return
            try:
                percent_value, eta, line = _progress_metrics(data)
                progress_callback.onProgressUpdate(percent_value, eta, line)
            except Exception as error:
                # A normal UI callback failure must not abort the transfer, but
                # an interrupted Java worker must unwind yt-dlp for Pause/Cancel.
                if _java_thread_interrupted() or "Download cancelled" in str(error):
                    raise KeyboardInterrupt("Download cancelled.") from error

        options["progress_hooks"].append(progress_hook)

    with YoutubeDL(options) as downloader:
        result = downloader.download([url])
    if result:
        raise RuntimeError(f"yt-dlp returned exit code {result}")
    return "OK"
