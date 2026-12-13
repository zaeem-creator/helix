#!/usr/bin/env python3
"""Helix Gmail & Google Calendar Adapter Worker.

Uses the authorized OAuth refresh token in `data/google_token.json` directly via
Python's standard library (zero external pip dependencies needed) and caches the
refreshed access token back to `data/google_token.json` atomically.
"""

from __future__ import annotations

import base64
import datetime as dt
import email.header
import email.message
import email.policy
import html.parser
import json
import os
import re
import sys
import tempfile
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

GMAIL_BASE = "https://gmail.googleapis.com/gmail/v1/users/me"
CAL_BASE = "https://www.googleapis.com/calendar/v3"


class _HTMLTextExtractor(html.parser.HTMLParser):
    def __init__(self) -> None:
        super().__init__()
        self._parts: list[str] = []
        self._skip = False

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        t = tag.lower()
        if t in ("script", "style", "head"):
            self._skip = True
        elif t in ("p", "br", "div", "li", "tr", "h1", "h2", "h3", "h4"):
            self._parts.append("\n")

    def handle_endtag(self, tag: str) -> None:
        if tag.lower() in ("script", "style", "head"):
            self._skip = False

    def handle_data(self, data: str) -> None:
        if not self._skip:
            self._parts.append(data)

    def get_text(self) -> str:
        raw = "".join(self._parts)
        raw = re.sub(r"[ \t]+", " ", raw)
        raw = re.sub(r"\n{3,}", "\n\n", raw)
        return raw.strip()


def _html_to_text(raw_html: str) -> str:
    parser = _HTMLTextExtractor()
    try:
        parser.feed(raw_html)
        return parser.get_text()
    except Exception:
        return re.sub(r"<[^>]+>", " ", raw_html).strip()


def _load_and_refresh_token(token_path: Path) -> tuple[str, dict[str, Any]]:
    if not token_path.is_file():
        raise RuntimeError("google_token_not_configured")
    creds = json.loads(token_path.read_text(encoding="utf-8"))
    token = (creds.get("token") or "").strip()
    expiry_str = (creds.get("expiry") or "").strip()
    now_utc = dt.datetime.now(dt.timezone.utc)

    still_valid = False
    if token and expiry_str:
        try:
            exp = dt.datetime.fromisoformat(expiry_str.replace("Z", "+00:00"))
            if exp.tzinfo is None:
                exp = exp.replace(tzinfo=dt.timezone.utc)
            still_valid = exp > (now_utc + dt.timedelta(seconds=90))
        except Exception:
            still_valid = False

    if still_valid:
        return token, creds

    refresh_token = (creds.get("refresh_token") or "").strip()
    client_id = (creds.get("client_id") or "").strip()
    client_secret = (creds.get("client_secret") or "").strip()
    token_uri = (creds.get("token_uri") or "https://oauth2.googleapis.com/token").strip()
    if not (refresh_token and client_id and client_secret):
        raise RuntimeError("google_token_missing_refresh_fields")

    form = urllib.parse.urlencode(
        {
            "client_id": client_id,
            "client_secret": client_secret,
            "refresh_token": refresh_token,
            "grant_type": "refresh_token",
        }
    ).encode("utf-8")
    req = urllib.request.Request(token_uri, data=form, method="POST")
    with urllib.request.urlopen(req, timeout=15) as resp:
        refreshed = json.loads(resp.read().decode("utf-8"))

    new_token = refreshed.get("access_token")
    if not new_token:
        raise RuntimeError("google_token_refresh_empty")

    expires_in = int(refreshed.get("expires_in", 3600))
    new_expiry = (now_utc + dt.timedelta(seconds=expires_in)).isoformat().replace("+00:00", "Z")
    creds["token"] = new_token
    creds["expiry"] = new_expiry

    try:
        fd, tmp_name = tempfile.mkstemp(dir=str(token_path.parent), prefix=".google_token_")
        try:
            os.chmod(fd, 0o600)
            with os.fdopen(fd, "w", encoding="utf-8") as fh:
                json.dump(creds, fh)
            os.replace(tmp_name, token_path)
        except Exception:
            if os.path.exists(tmp_name):
                os.unlink(tmp_name)
    except Exception:
        pass

    return new_token, creds


def _api_call(
    access_token: str,
    url: str,
    method: str = "GET",
    query: dict[str, Any] | list[tuple[str, Any]] | None = None,
    body: dict[str, Any] | None = None,
) -> dict[str, Any]:
    if query:
        qs = urllib.parse.urlencode(query, doseq=True)
        sep = "&" if "?" in url else "?"
        url = f"{url}{sep}{qs}"
    data = None
    headers = {"Authorization": f"Bearer {access_token}"}
    if body is not None:
        data = json.dumps(body).encode("utf-8")
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=20) as resp:
            raw = resp.read().decode("utf-8")
            return json.loads(raw) if raw.strip() else {}
    except urllib.error.HTTPError as err:
        detail = err.read().decode("utf-8", errors="replace")
        try:
            parsed = json.loads(detail)
            msg = parsed.get("error", {}).get("message") or detail[:300]
        except Exception:
            msg = detail[:300]
        raise RuntimeError(f"google_http_{err.code}:{msg}") from err


def _headers_map(payload: dict[str, Any]) -> dict[str, str]:
    out: dict[str, str] = {}
    for h in payload.get("headers") or []:
        name = (h.get("name") or "").lower()
        val = h.get("value") or ""
        if name and name not in out:
            out[name] = val
    return out


def _decode_b64url(data: str) -> str:
    if not data:
        return ""
    pad = "=" * ((4 - len(data) % 4) % 4)
    raw = base64.urlsafe_b64decode((data + pad).encode("ascii"))
    return raw.decode("utf-8", errors="replace")


def _extract_body_text(payload: dict[str, Any]) -> str:
    mime = (payload.get("mimeType") or "").lower()
    body_data = (payload.get("body") or {}).get("data") or ""
    if mime == "text/plain" and body_data:
        return _decode_b64url(body_data).strip()

    parts = payload.get("parts") or []
    plain_chunks: list[str] = []
    html_chunks: list[str] = []

    def walk(p: dict[str, Any]) -> None:
        pm = (p.get("mimeType") or "").lower()
        bd = (p.get("body") or {}).get("data") or ""
        if pm == "text/plain" and bd:
            plain_chunks.append(_decode_b64url(bd))
        elif pm == "text/html" and bd:
            html_chunks.append(_decode_b64url(bd))
        for sub in p.get("parts") or []:
            walk(sub)

    for part in parts:
        walk(part)

    if plain_chunks:
        return "\n\n".join(c.strip() for c in plain_chunks if c.strip()).strip()
    if html_chunks:
        return "\n\n".join(_html_to_text(c) for c in html_chunks if c.strip()).strip()
    if mime == "text/html" and body_data:
        return _html_to_text(_decode_b64url(body_data))
    if body_data:
        return _decode_b64url(body_data).strip()
    return ""


def _format_msg_meta(msg: dict[str, Any]) -> dict[str, Any]:
    payload = msg.get("payload") or {}
    hdrs = _headers_map(payload)
    labels = msg.get("labelIds") or []
    return {
        "id": msg.get("id"),
        "thread_id": msg.get("threadId"),
        "from": hdrs.get("from", ""),
        "to": hdrs.get("to", ""),
        "subject": hdrs.get("subject", "(no subject)"),
        "date": hdrs.get("date", ""),
        "snippet": (msg.get("snippet") or "").strip(),
        "unread": "UNREAD" in labels,
        "labels": labels,
    }


def _build_rfc2822(
    to_addr: str,
    subject: str,
    body_text: str,
    cc: str = "",
    bcc: str = "",
    in_reply_to: str = "",
    references: str = "",
) -> str:
    msg = email.message.EmailMessage(policy=email.policy.SMTPUTF8)
    msg["To"] = to_addr
    if cc.strip():
        msg["Cc"] = cc.strip()
    if bcc.strip():
        msg["Bcc"] = bcc.strip()
    msg["Subject"] = subject
    if in_reply_to.strip():
        msg["In-Reply-To"] = in_reply_to.strip()
    if references.strip():
        msg["References"] = references.strip()
    msg.set_content(body_text)
    raw_bytes = msg.as_bytes()
    return base64.urlsafe_b64encode(raw_bytes).decode("ascii").rstrip("=")


def _local_tz() -> dt.tzinfo:
    return dt.datetime.now().astimezone().tzinfo or dt.timezone.utc


def _local_tz_iana() -> str:
    try:
        target = os.readlink("/etc/localtime")
        if "zoneinfo/" in target:
            return target.split("zoneinfo/", 1)[1]
    except Exception:
        pass
    return "America/Indiana/Indianapolis"


def _parse_iso_bound(raw: str, default_dt: dt.datetime, end_of_day_if_date: bool = False) -> str:
    s = (raw or "").strip()
    tz = _local_tz()
    if not s:
        return default_dt.isoformat()
    if len(s) == 10 and re.match(r"^\d{4}-\d{2}-\d{2}$", s):
        d = dt.date.fromisoformat(s)
        t = dt.time(23, 59, 59) if end_of_day_if_date else dt.time(0, 0, 0)
        return dt.datetime.combine(d, t, tzinfo=tz).isoformat()
    parsed = dt.datetime.fromisoformat(s.replace("Z", "+00:00"))
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=tz)
    return parsed.isoformat()


def _format_event(ev: dict[str, Any], cal_name: str = "") -> dict[str, Any]:
    start_obj = ev.get("start") or {}
    end_obj = ev.get("end") or {}
    all_day = "date" in start_obj and "dateTime" not in start_obj
    start_val = start_obj.get("dateTime") or start_obj.get("date") or ""
    end_val = end_obj.get("dateTime") or end_obj.get("date") or ""
    out: dict[str, Any] = {
        "id": ev.get("id"),
        "summary": ev.get("summary") or "(Untitled event)",
        "start": start_val,
        "end": end_val,
        "all_day": all_day,
        "status": ev.get("status", "confirmed"),
    }
    if cal_name:
        out["calendar"] = cal_name
    if ev.get("location"):
        out["location"] = ev["location"]
    if ev.get("hangoutLink"):
        out["meet_link"] = ev["hangoutLink"]
    if ev.get("description"):
        out["description"] = str(ev["description"])[:600]
    if ev.get("htmlLink"):
        out["link"] = ev["htmlLink"]
    return out


# ── Actions ──────────────────────────────────────────────────────────────────


def do_gmail_summary(tok: str, params: dict[str, Any]) -> dict[str, Any]:
    max_results = max(1, min(int(params.get("max_results") or 10), 25))
    prof = _api_call(tok, f"{GMAIL_BASE}/profile")
    inbox_lbl = _api_call(tok, f"{GMAIL_BASE}/labels/INBOX")
    unread_query = params.get("query") or "in:inbox"
    listing = _api_call(
        tok,
        f"{GMAIL_BASE}/messages",
        query={"q": unread_query, "maxResults": max_results},
    )
    items: list[dict[str, Any]] = []
    for stub in listing.get("messages") or []:
        mid = stub.get("id")
        if not mid:
            continue
        m = _api_call(
            tok,
            f"{GMAIL_BASE}/messages/{mid}",
            query=[
                ("format", "metadata"),
                ("metadataHeaders", "From"),
                ("metadataHeaders", "To"),
                ("metadataHeaders", "Subject"),
                ("metadataHeaders", "Date"),
            ],
        )
        items.append(_format_msg_meta(m))
    return {
        "ok": True,
        "account": prof.get("emailAddress"),
        "unread_count": inbox_lbl.get("messagesUnread", 0),
        "inbox_total": inbox_lbl.get("messagesTotal", 0),
        "inbox_unread": inbox_lbl.get("messagesUnread", 0),
        "threads_unread": inbox_lbl.get("threadsUnread", 0),
        "messages": items,
    }


def do_gmail_search(tok: str, params: dict[str, Any]) -> dict[str, Any]:
    query = (params.get("query") or "in:inbox").strip()
    max_results = max(1, min(int(params.get("max_results") or 15), 40))
    listing = _api_call(
        tok,
        f"{GMAIL_BASE}/messages",
        query={"q": query, "maxResults": max_results},
    )
    items: list[dict[str, Any]] = []
    for stub in listing.get("messages") or []:
        mid = stub.get("id")
        if not mid:
            continue
        m = _api_call(
            tok,
            f"{GMAIL_BASE}/messages/{mid}",
            query=[
                ("format", "metadata"),
                ("metadataHeaders", "From"),
                ("metadataHeaders", "To"),
                ("metadataHeaders", "Subject"),
                ("metadataHeaders", "Date"),
            ],
        )
        items.append(_format_msg_meta(m))
    return {
        "ok": True,
        "query": query,
        "count": len(items),
        "messages": items,
    }


def do_gmail_read(tok: str, params: dict[str, Any]) -> dict[str, Any]:
    msg_id = (params.get("message_id") or "").strip()
    thread_id = (params.get("thread_id") or "").strip()
    max_chars = int(params.get("max_chars") or 12000)

    if thread_id:
        t = _api_call(tok, f"{GMAIL_BASE}/threads/{urllib.parse.quote(thread_id)}", query={"format": "full"})
        msgs_out = []
        for m in t.get("messages") or []:
            meta = _format_msg_meta(m)
            meta["body"] = _extract_body_text(m.get("payload") or {})[:max_chars]
            msgs_out.append(meta)
        return {"ok": True, "thread_id": thread_id, "message_count": len(msgs_out), "messages": msgs_out}

    if not msg_id:
        return {"ok": False, "error": "missing_message_or_thread_id"}

    m = _api_call(tok, f"{GMAIL_BASE}/messages/{urllib.parse.quote(msg_id)}", query={"format": "full"})
    meta = _format_msg_meta(m)
    payload = m.get("payload") or {}
    hdrs = _headers_map(payload)
    meta["message_id_header"] = hdrs.get("message-id", "")
    meta["references"] = hdrs.get("references", "")
    meta["body"] = _extract_body_text(payload)[:max_chars]
    return {"ok": True, "message": meta}


def _prepare_reply_headers(tok: str, reply_to_id: str) -> tuple[str, str, str, str, str]:
    orig = _api_call(
        tok,
        f"{GMAIL_BASE}/messages/{urllib.parse.quote(reply_to_id)}",
        query=[
            ("format", "metadata"),
            ("metadataHeaders", "From"),
            ("metadataHeaders", "Reply-To"),
            ("metadataHeaders", "Subject"),
            ("metadataHeaders", "Message-ID"),
            ("metadataHeaders", "References"),
        ],
    )
    hdrs = _headers_map(orig.get("payload") or {})
    reply_addr = hdrs.get("reply-to") or hdrs.get("from") or ""
    subj = hdrs.get("subject") or ""
    if subj and not subj.lower().startswith("re:"):
        subj = f"Re: {subj}"
    msg_id_hdr = hdrs.get("message-id") or ""
    refs = hdrs.get("references") or ""
    refs = f"{refs} {msg_id_hdr}".strip() if msg_id_hdr else refs
    return orig.get("threadId") or "", reply_addr, subj, msg_id_hdr, refs


def do_gmail_draft(tok: str, params: dict[str, Any]) -> dict[str, Any]:
    reply_to_id = (params.get("reply_to_message_id") or "").strip()
    thread_id = (params.get("thread_id") or "").strip()
    to_addr = (params.get("to") or "").strip()
    subject = (params.get("subject") or "").strip()
    body = params.get("body") or ""
    cc = (params.get("cc") or "").strip()
    bcc = (params.get("bcc") or "").strip()
    in_reply_to = ""
    references = ""

    if reply_to_id:
        orig_tid, orig_from, orig_subj, in_reply_to, references = _prepare_reply_headers(tok, reply_to_id)
        thread_id = thread_id or orig_tid
        to_addr = to_addr or orig_from
        subject = subject or orig_subj

    if not to_addr:
        return {"ok": False, "error": "missing_to_address"}

    raw = _build_rfc2822(to_addr, subject, body, cc=cc, bcc=bcc, in_reply_to=in_reply_to, references=references)
    msg_obj: dict[str, Any] = {"raw": raw}
    if thread_id:
        msg_obj["threadId"] = thread_id

    res = _api_call(tok, f"{GMAIL_BASE}/drafts", method="POST", body={"message": msg_obj})
    return {
        "ok": True,
        "draft_id": res.get("id"),
        "message_id": (res.get("message") or {}).get("id"),
        "to": to_addr,
        "subject": subject,
    }


def do_gmail_send(tok: str, params: dict[str, Any]) -> dict[str, Any]:
    draft_id = (params.get("draft_id") or "").strip()
    if draft_id:
        res = _api_call(tok, f"{GMAIL_BASE}/drafts/send", method="POST", body={"id": draft_id})
        return {"ok": True, "sent_draft_id": draft_id, "id": res.get("id"), "thread_id": res.get("threadId")}

    reply_to_id = (params.get("reply_to_message_id") or "").strip()
    thread_id = (params.get("thread_id") or "").strip()
    to_addr = (params.get("to") or "").strip()
    subject = (params.get("subject") or "").strip()
    body = params.get("body") or ""
    cc = (params.get("cc") or "").strip()
    bcc = (params.get("bcc") or "").strip()
    in_reply_to = ""
    references = ""

    if reply_to_id:
        orig_tid, orig_from, orig_subj, in_reply_to, references = _prepare_reply_headers(tok, reply_to_id)
        thread_id = thread_id or orig_tid
        to_addr = to_addr or orig_from
        subject = subject or orig_subj

    if not to_addr:
        return {"ok": False, "error": "missing_to_address"}

    raw = _build_rfc2822(to_addr, subject, body, cc=cc, bcc=bcc, in_reply_to=in_reply_to, references=references)
    msg_obj: dict[str, Any] = {"raw": raw}
    if thread_id:
        msg_obj["threadId"] = thread_id

    res = _api_call(tok, f"{GMAIL_BASE}/messages/send", method="POST", body=msg_obj)
    return {
        "ok": True,
        "id": res.get("id"),
        "thread_id": res.get("threadId"),
        "to": to_addr,
        "subject": subject,
    }


def do_gmail_modify(tok: str, params: dict[str, Any]) -> dict[str, Any]:
    msg_id = (params.get("message_id") or "").strip()
    if not msg_id:
        return {"ok": False, "error": "missing_message_id"}
    add_labels: list[str] = list(params.get("add_labels") or [])
    remove_labels: list[str] = list(params.get("remove_labels") or [])
    if params.get("archive") is True and "INBOX" not in remove_labels:
        remove_labels.append("INBOX")
    if params.get("mark_read") is True and "UNREAD" not in remove_labels:
        remove_labels.append("UNREAD")
    if params.get("mark_unread") is True and "UNREAD" not in add_labels:
        add_labels.append("UNREAD")
    if params.get("star") is True and "STARRED" not in add_labels:
        add_labels.append("STARRED")
    if params.get("trash") is True:
        res = _api_call(tok, f"{GMAIL_BASE}/messages/{urllib.parse.quote(msg_id)}/trash", method="POST")
        return {"ok": True, "id": res.get("id"), "trashed": True}

    res = _api_call(
        tok,
        f"{GMAIL_BASE}/messages/{urllib.parse.quote(msg_id)}/modify",
        method="POST",
        body={"addLabelIds": add_labels, "removeLabelIds": remove_labels},
    )
    return {"ok": True, "id": res.get("id"), "labels": res.get("labelIds", [])}


def do_calendar_calendars(tok: str, _params: dict[str, Any]) -> dict[str, Any]:
    res = _api_call(tok, f"{CAL_BASE}/users/me/calendarList")
    cals = []
    for item in res.get("items") or []:
        cals.append(
            {
                "id": item.get("id"),
                "summary": item.get("summary"),
                "primary": bool(item.get("primary")),
                "access_role": item.get("accessRole"),
                "time_zone": item.get("timeZone"),
            }
        )
    return {"ok": True, "calendars": cals}


def do_calendar_events(tok: str, params: dict[str, Any]) -> dict[str, Any]:
    now_local = dt.datetime.now().astimezone()
    days = max(1, min(int(params.get("days") or 7), 90))
    default_start = now_local.replace(hour=0, minute=0, second=0, microsecond=0)
    default_end = default_start + dt.timedelta(days=days)

    time_min = _parse_iso_bound(params.get("time_min") or "", default_start, end_of_day_if_date=False)
    time_max = _parse_iso_bound(params.get("time_max") or "", default_end, end_of_day_if_date=True)
    max_results = max(1, min(int(params.get("max_results") or 40), 150))
    query_str = (params.get("query") or "").strip()
    cal_id = (params.get("calendar_id") or "").strip()
    include_all = params.get("all_calendars", True) if not cal_id else False

    targets: list[tuple[str, str]] = []
    if include_all:
        clist = _api_call(tok, f"{CAL_BASE}/users/me/calendarList")
        for c in clist.get("items") or []:
            if c.get("selected", True) and c.get("id"):
                cid = str(c["id"])
                if "holiday@group.v.calendar.google.com" in cid and not params.get("include_holidays", False):
                    continue
                targets.append((cid, c.get("summary") or cid))
    else:
        cid = cal_id or "primary"
        targets.append((cid, cid))

    events: list[dict[str, Any]] = []
    for cid, cname in targets:
        q: dict[str, Any] = {
            "timeMin": time_min,
            "timeMax": time_max,
            "singleEvents": "true",
            "orderBy": "startTime",
            "maxResults": max_results,
        }
        if query_str:
            q["q"] = query_str
        res = _api_call(tok, f"{CAL_BASE}/calendars/{urllib.parse.quote(cid, safe='')}/events", query=q)
        for ev in res.get("items") or []:
            if ev.get("status") == "cancelled":
                continue
            events.append(_format_event(ev, cal_name=cname))

    events.sort(key=lambda e: e.get("start") or "")
    return {
        "ok": True,
        "time_min": time_min,
        "time_max": time_max,
        "count": len(events),
        "events": events[:max_results],
    }


def _build_event_times(start_str: str, end_str: str, tz_name: str) -> tuple[dict[str, str], dict[str, str]]:
    s = start_str.strip()
    e = end_str.strip()
    if len(s) == 10 and re.match(r"^\d{4}-\d{2}-\d{2}$", s):
        start_d = dt.date.fromisoformat(s)
        if e and len(e) == 10 and re.match(r"^\d{4}-\d{2}-\d{2}$", e):
            end_d = dt.date.fromisoformat(e)
            if end_d <= start_d:
                end_d = start_d + dt.timedelta(days=1)
        else:
            end_d = start_d + dt.timedelta(days=1)
        return {"date": start_d.isoformat()}, {"date": end_d.isoformat()}

    tz = _local_tz()
    sdt = dt.datetime.fromisoformat(s.replace("Z", "+00:00"))
    if sdt.tzinfo is None:
        sdt = sdt.replace(tzinfo=tz)
    if e:
        edt = dt.datetime.fromisoformat(e.replace("Z", "+00:00"))
        if edt.tzinfo is None:
            edt = edt.replace(tzinfo=tz)
    else:
        edt = sdt + dt.timedelta(hours=1)
    return (
        {"dateTime": sdt.isoformat(), "timeZone": tz_name},
        {"dateTime": edt.isoformat(), "timeZone": tz_name},
    )


def do_calendar_create(tok: str, params: dict[str, Any]) -> dict[str, Any]:
    summary = (params.get("summary") or "").strip()
    start_str = (params.get("start") or "").strip()
    end_str = (params.get("end") or "").strip()
    if not summary or not start_str:
        return {"ok": False, "error": "missing_summary_or_start"}

    cal_id = (params.get("calendar_id") or "primary").strip()
    tz_name = (params.get("time_zone") or _local_tz_iana()).strip()
    start_obj, end_obj = _build_event_times(start_str, end_str, tz_name)

    body: dict[str, Any] = {
        "summary": summary,
        "start": start_obj,
        "end": end_obj,
    }
    if params.get("location"):
        body["location"] = str(params["location"]).strip()
    if params.get("description"):
        body["description"] = str(params["description"])
    attendees = params.get("attendees") or []
    if isinstance(attendees, list) and attendees:
        body["attendees"] = [{"email": str(a).strip()} for a in attendees if str(a).strip()]

    ev = _api_call(
        tok,
        f"{CAL_BASE}/calendars/{urllib.parse.quote(cal_id, safe='')}/events",
        method="POST",
        body=body,
    )
    return {"ok": True, "event": _format_event(ev, cal_name=cal_id)}


def do_calendar_update(tok: str, params: dict[str, Any]) -> dict[str, Any]:
    event_id = (params.get("event_id") or "").strip()
    if not event_id:
        return {"ok": False, "error": "missing_event_id"}
    cal_id = (params.get("calendar_id") or "primary").strip()
    tz_name = (params.get("time_zone") or _local_tz_iana()).strip()

    patch: dict[str, Any] = {}
    if "summary" in params and params["summary"] is not None:
        patch["summary"] = str(params["summary"]).strip()
    if "location" in params and params["location"] is not None:
        patch["location"] = str(params["location"]).strip()
    if "description" in params and params["description"] is not None:
        patch["description"] = str(params["description"])
    if params.get("start"):
        start_obj, end_obj = _build_event_times(str(params["start"]), str(params.get("end") or ""), tz_name)
        patch["start"] = start_obj
        patch["end"] = end_obj

    ev = _api_call(
        tok,
        f"{CAL_BASE}/calendars/{urllib.parse.quote(cal_id, safe='')}/events/{urllib.parse.quote(event_id, safe='')}",
        method="PATCH",
        body=patch,
    )
    return {"ok": True, "event": _format_event(ev, cal_name=cal_id)}


def do_calendar_delete(tok: str, params: dict[str, Any]) -> dict[str, Any]:
    event_id = (params.get("event_id") or "").strip()
    if not event_id:
        return {"ok": False, "error": "missing_event_id"}
    cal_id = (params.get("calendar_id") or "primary").strip()
    _api_call(
        tok,
        f"{CAL_BASE}/calendars/{urllib.parse.quote(cal_id, safe='')}/events/{urllib.parse.quote(event_id, safe='')}",
        method="DELETE",
    )
    return {"ok": True, "deleted_event_id": event_id, "calendar_id": cal_id}


ACTIONS = {
    "gmail.summary": do_gmail_summary,
    "gmail.search": do_gmail_search,
    "gmail.read": do_gmail_read,
    "gmail.draft": do_gmail_draft,
    "gmail.send": do_gmail_send,
    "gmail.modify": do_gmail_modify,
    "calendar.calendars": do_calendar_calendars,
    "calendar.events": do_calendar_events,
    "calendar.create": do_calendar_create,
    "calendar.update": do_calendar_update,
    "calendar.delete": do_calendar_delete,
}


def main() -> int:
    raw = sys.stdin.read().strip()
    req = json.loads(raw) if raw else {}
    action = (req.get("action") or "").strip()
    params = req.get("params") or {}
    token_file = Path(req.get("token_path") or "data/google_token.json")

    fn = ACTIONS.get(action)
    if not fn:
        print(json.dumps({"ok": False, "error": f"unknown_mail_cal_action:{action}"}))
        return 1

    try:
        access_token, _ = _load_and_refresh_token(token_file)
        out = fn(access_token, params)
    except Exception as exc:
        out = {"ok": False, "error": str(exc)}

    print(json.dumps(out))
    return 0 if out.get("ok") else 1


if __name__ == "__main__":
    raise SystemExit(main())
