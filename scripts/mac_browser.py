#!/usr/bin/env python3
"""Helix Dedicated Headless Browser Worker (Playwright Chromium on Mac mini).

Runs silently on the Mac mini without touching the user's Windows laptop:
  - fetch: Render JS-heavy URL and return clean text, links, status, and console errors.
  - screenshot: Capture desktop (1440x900) or mobile (440x956 iPhone 17 Pro Max) PNG.
  - check: Run site health, status code, load time, failed network requests, and console audit.
"""

from __future__ import annotations

import argparse
import json
import time
from pathlib import Path
from typing import Any


def normalize_url(raw: str) -> str:
    u = raw.strip()
    if not u.startswith(("http://", "https://")):
        u = "https://" + u
    return u


def run_browser_action(
    cmd: str,
    url: str,
    out_path: str = "",
    viewport: str = "desktop",
    full_page: bool = False,
    wait_ms: int = 800,
    max_chars: int = 16000,
) -> dict[str, Any]:
    from playwright.sync_api import sync_playwright

    t0 = time.time()
    target = normalize_url(url)
    vp = {"width": 440, "height": 956} if viewport == "mobile" else {"width": 1440, "height": 900}
    dpr = 2 if viewport == "mobile" else 1

    console_errors: list[str] = []
    failed_requests: list[str] = []

    with sync_playwright() as p:
        browser = p.chromium.launch(headless=True)
        context = browser.new_context(
            viewport=vp,
            device_scale_factor=dpr,
            user_agent=(
                "Mozilla/5.0 (iPhone; CPU iPhone OS 19_0 like Mac OS X) AppleWebKit/605.1.15 "
                "(KHTML, like Gecko) Version/19.0 Mobile/15E148 Safari/604.1"
                if viewport == "mobile"
                else "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_0) AppleWebKit/537.36 "
                "(KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36"
            ),
        )
        page = context.new_page()
        page.on(
            "console",
            lambda msg: console_errors.append(msg.text[:240]) if msg.type == "error" else None,
        )
        page.on(
            "requestfailed",
            lambda req: failed_requests.append(f"{req.method} {req.url} ({req.failure})")
            if len(failed_requests) < 20
            else None,
        )
        resp = page.goto(target, wait_until="domcontentloaded", timeout=30000)
        try:
            page.wait_for_load_state("networkidle", timeout=6000)
        except Exception:
            pass
        if wait_ms > 0:
            page.wait_for_timeout(min(wait_ms, 5000))

        status = resp.status if resp else 0
        final_url = page.url
        title = page.title()

        result: dict[str, Any] = {
            "ok": True,
            "url": final_url,
            "title": title,
            "status": status,
            "viewport": viewport,
            "console_errors": console_errors[:15],
            "failed_requests": failed_requests[:15],
            "elapsed_s": round(time.time() - t0, 2),
        }

        if cmd == "fetch":
            text = page.evaluate(
                """() => {
                    const clone = document.body ? document.body.cloneNode(true) : null;
                    if (!clone) return '';
                    clone.querySelectorAll('script,style,noscript,svg').forEach(e => e.remove());
                    return (clone.innerText || '').replace(/\\n{3,}/g, '\\n\\n').trim();
                }"""
            )
            links = page.evaluate(
                """() => Array.from(document.querySelectorAll('a[href]')).slice(0, 40).map(a => ({
                    text: (a.innerText || '').trim().slice(0, 80),
                    href: a.href
                })).filter(x => x.href.startsWith('http'))"""
            )
            result["text"] = (text or "")[:max_chars]
            result["chars"] = len(text or "")
            result["links"] = links
        elif cmd == "screenshot":
            dst = Path(out_path).resolve()
            dst.parent.mkdir(parents=True, exist_ok=True)
            page.screenshot(path=str(dst), full_page=full_page)
            result["path"] = str(dst)
            result["bytes"] = dst.stat().st_size
        elif cmd == "check":
            metrics = page.evaluate(
                """() => ({
                    scroll_width: document.documentElement.scrollWidth,
                    client_width: document.documentElement.clientWidth,
                    h1: (document.querySelector('h1')?.innerText || '').trim().slice(0, 140),
                    images_broken: Array.from(document.images).filter(i => i.complete && i.naturalWidth === 0).length
                })"""
            )
            result["horizontal_overflow"] = metrics["scroll_width"] > metrics["client_width"] + 2
            result["h1"] = metrics["h1"]
            result["images_broken"] = metrics["images_broken"]
            result["healthy"] = (
                200 <= status < 400
                and len(console_errors) == 0
                and metrics["images_broken"] == 0
            )

        browser.close()
    result["elapsed_s"] = round(time.time() - t0, 2)
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description="Helix Mac Mini Headless Browser Worker")
    sub = parser.add_subparsers(dest="cmd", required=True)

    for name in ("fetch", "screenshot", "check"):
        p = sub.add_parser(name)
        p.add_argument("--url", required=True)
        p.add_argument("--viewport", default="desktop", choices=["desktop", "mobile"])
        p.add_argument("--wait-ms", type=int, default=800)
        if name == "screenshot":
            p.add_argument("--out", required=True)
            p.add_argument("--full-page", action="store_true")
        if name == "fetch":
            p.add_argument("--max-chars", type=int, default=16000)

    args = parser.parse_args()
    try:
        res = run_browser_action(
            cmd=args.cmd,
            url=args.url,
            out_path=getattr(args, "out", ""),
            viewport=args.viewport,
            full_page=getattr(args, "full_page", False),
            wait_ms=args.wait_ms,
            max_chars=getattr(args, "max_chars", 16000),
        )
    except Exception as exc:
        res = {"ok": False, "error": str(exc)}

    print(json.dumps(res))
    return 0 if res.get("ok") else 1


if __name__ == "__main__":
    raise SystemExit(main())
