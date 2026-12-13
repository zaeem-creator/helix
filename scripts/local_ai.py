#!/usr/bin/env python3
"""Helix M6 Local AI Sidecar (Ollama qwen3:4b / gemma3:4b + PDF text extraction).

Runs on the Mac mini with zero cloud token usage:
  - extract-text: Extract clean UTF-8 text from PDF, Markdown, CSV, JSON, code, or plain text.
  - summarize: Summarize text or any file locally via M6 Ollama.
  - distill-turns: Extract durable atomic facts from recent conversation turns locally.
"""

from __future__ import annotations

import argparse
import json
import sys
import time
import urllib.request
from pathlib import Path
from typing import Any

OLLAMA_URL = "http://127.0.0.1:11434"
DEFAULT_MODEL = "gemma3:4b"


def extract_file_text(path: Path, max_chars: int = 48000) -> tuple[str, int]:
    ext = path.suffix.lower()
    if ext == ".pdf":
        from pypdf import PdfReader

        reader = PdfReader(str(path))
        pages = len(reader.pages)
        parts: list[str] = []
        total = 0
        for idx, page in enumerate(reader.pages, 1):
            txt = (page.extract_text() or "").strip()
            if txt:
                chunk = f"[Page {idx}]\n{txt}"
                parts.append(chunk)
                total += len(chunk)
                if total >= max_chars:
                    break
        return "\n\n".join(parts)[:max_chars], pages
    if ext == ".docx":
        import xml.etree.ElementTree as ET
        import zipfile

        with zipfile.ZipFile(str(path), "r") as zf:
            xml_bytes = zf.read("word/document.xml")
        root = ET.fromstring(xml_bytes)
        ns = {"w": "http://schemas.openxmlformats.org/wordprocessingml/2006/main"}
        paras: list[str] = []
        for p in root.findall(".//w:p", ns):
            runs = [t.text for t in p.findall(".//w:t", ns) if t.text]
            line = "".join(runs).strip()
            if line:
                paras.append(line)
        return "\n".join(paras)[:max_chars], max(1, len(paras) // 35)
    raw = path.read_bytes()
    text = raw.decode("utf-8", errors="replace")
    return text[:max_chars], 1


def ollama_generate(prompt: str, model: str = DEFAULT_MODEL, system: str = "", timeout_s: int = 90) -> dict[str, Any]:
    t0 = time.time()
    payload: dict[str, Any] = {
        "model": model,
        "prompt": prompt,
        "stream": False,
        "keep_alive": "24h",
        "options": {"temperature": 0.2, "num_ctx": 8192},
    }
    if model.startswith("qwen3"):
        payload["think"] = False
    if system:
        payload["system"] = system
    req = urllib.request.Request(
        f"{OLLAMA_URL}/api/generate",
        data=json.dumps(payload).encode("utf-8"),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=timeout_s) as resp:
        data = json.loads(resp.read().decode("utf-8"))
    out = (data.get("response") or "").strip()
    return {
        "ok": True,
        "model": model,
        "text": out,
        "elapsed_s": round(time.time() - t0, 2),
    }


def cmd_extract_text(args: argparse.Namespace) -> dict[str, Any]:
    p = Path(args.path).expanduser().resolve()
    if not p.is_file():
        return {"ok": False, "error": f"file_not_found:{p}"}
    text, pages = extract_file_text(p, max_chars=args.max_chars)
    return {
        "ok": True,
        "path": str(p),
        "name": p.name,
        "pages": pages,
        "chars": len(text),
        "text": text,
    }


def cmd_summarize(args: argparse.Namespace) -> dict[str, Any]:
    source_text = args.text or ""
    source_name = "inline text"
    if args.path:
        p = Path(args.path).expanduser().resolve()
        if not p.is_file():
            return {"ok": False, "error": f"file_not_found:{p}"}
        source_text, _ = extract_file_text(p, max_chars=24000)
        source_name = p.name
    if not source_text.strip():
        return {"ok": False, "error": "empty_input"}

    focus = args.focus.strip() if args.focus else ""
    focus_line = f"\nFocus specifically on: {focus}" if focus else ""
    prompt = (
        f"Summarize the following content from {source_name} in concise plain English bullet points. "
        f"Keep key numbers, dates, filenames, decisions, and action items. No filler and no em-dashes.{focus_line}\n\n"
        f"{source_text[:18000]}"
    )
    res = ollama_generate(prompt, model=args.model)
    return {
        "ok": True,
        "source": source_name,
        "model": res["model"],
        "elapsed_s": res["elapsed_s"],
        "chars": len(source_text),
        "summary": res["text"],
    }


def cmd_distill_turns(args: argparse.Namespace) -> dict[str, Any]:
    raw_in = sys.stdin.read().strip()
    if not raw_in:
        return {"ok": True, "memories": []}
    prompt = (
        "Extract ONLY genuinely durable facts, preferences, decisions, or standing instructions about the user "
        "or their projects from these conversation turns. Ignore small talk, temporary status, or generic questions. "
        "Return strict JSON array only: [{\"kind\":\"fact|preference|decision|instruction\",\"text\":\"...\",\"tags\":\"comma,tags\"}]. "
        "Return [] if nothing durable is present.\n\n"
        f"{raw_in[:16000]}"
    )
    res = ollama_generate(prompt, model=args.model)
    txt = res["text"]
    start = txt.find("[")
    end = txt.rfind("]")
    memories: list[dict[str, Any]] = []
    if start != -1 and end != -1 and end > start:
        try:
            parsed = json.loads(txt[start : end + 1])
            if isinstance(parsed, list):
                for item in parsed:
                    if isinstance(item, dict) and str(item.get("text", "")).strip():
                        memories.append(
                            {
                                "kind": str(item.get("kind", "fact")).strip().lower(),
                                "text": str(item.get("text", "")).strip(),
                                "tags": str(item.get("tags", "")).strip(),
                            }
                        )
        except Exception:
            pass
    return {"ok": True, "model": res["model"], "elapsed_s": res["elapsed_s"], "memories": memories}


def main() -> int:
    parser = argparse.ArgumentParser(description="Helix M6 Local AI Sidecar")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_ext = sub.add_parser("extract-text")
    p_ext.add_argument("--path", required=True)
    p_ext.add_argument("--max-chars", type=int, default=48000)

    p_sum = sub.add_parser("summarize")
    p_sum.add_argument("--path", default="")
    p_sum.add_argument("--text", default="")
    p_sum.add_argument("--focus", default="")
    p_sum.add_argument("--model", default=DEFAULT_MODEL)

    p_dis = sub.add_parser("distill-turns")
    p_dis.add_argument("--model", default=DEFAULT_MODEL)

    args = parser.parse_args()
    try:
        if args.cmd == "extract-text":
            res = cmd_extract_text(args)
        elif args.cmd == "summarize":
            res = cmd_summarize(args)
        elif args.cmd == "distill-turns":
            res = cmd_distill_turns(args)
        else:
            res = {"ok": False, "error": f"unknown_cmd:{args.cmd}"}
    except Exception as exc:
        res = {"ok": False, "error": str(exc)}

    print(json.dumps(res))
    return 0 if res.get("ok") else 1


if __name__ == "__main__":
    raise SystemExit(main())
