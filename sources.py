"""Bounded, read-only collectors. All remote strings are untrusted evidence."""
from __future__ import annotations

import csv
import hashlib
import html
import json
import math
import os
import re
import time
from datetime import datetime, timedelta, timezone
from email.utils import parsedate_to_datetime
from pathlib import Path
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode, urlsplit, quote
from urllib.request import Request, build_opener, HTTPRedirectHandler
import xml.etree.ElementTree as ET


class SourceError(Exception):
    pass


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def date(value):
    if not value:
        return None
    try:
        if isinstance(value, (float, int)):
            return datetime.fromtimestamp(value, timezone.utc)
        d = datetime.fromisoformat(str(value).replace("Z", "+00:00"))
    except (TypeError, ValueError, OverflowError, OSError):
        try:
            d = parsedate_to_datetime(str(value))
        except (TypeError, ValueError, OverflowError):
            return None
    return d.replace(tzinfo=timezone.utc) if d.tzinfo is None else d.astimezone(timezone.utc)


def iso(d):
    return d.isoformat().replace("+00:00", "Z")


def number(value, nonnegative=False):
    try:
        n = float(value)
        return n if math.isfinite(n) and (not nonnegative or n >= 0) else None
    except (ValueError, TypeError):
        return None


def clean(value, size=300):
    return " ".join(html.unescape(re.sub(r"<[^>]*>", " ", str(value or ""))).split())[:size]


def safe_url(value):
    try:
        u = urlsplit(str(value or ""))
        if u.scheme in {"http", "https"} and u.hostname and not (u.username or u.password):
            return str(value).strip()
    except ValueError:
        pass
    return ""


def record(source, native_id, title, url, description="", timestamp=None,
           category="", engagement=None, mrr=None, revenue=None, growth=None, basis="none",
           date_precision=None):
    url = safe_url(url)
    title = clean(title, 160)
    if not title or not url:
        return None
    ident = hashlib.sha256(f"{source}\0{native_id or url}".encode()).hexdigest()[:16]
    stamp = date(timestamp)
    return {"id": f"{source}:{ident}", "source": source, "title": title,
            "url": url, "description": clean(description, 500),
            "date": iso(stamp) if stamp else None, "date_precision": date_precision,
            "source_category": clean(category, 80),
            "engagement": number(engagement, True), "mrr_usd": number(mrr, True),
            "revenue_30d_usd": number(revenue, True), "revenue_growth_30d_pct": number(growth),
            "revenue_basis": basis}


class Client:
    """One sequential, paced client per source; no retries or redirects."""
    def __init__(self, budget, rpm, timeout):
        self.cap = budget
        self.rpm = rpm
        self.timeout = timeout
        self.requests = 0
        self.last = None

    def reserve(self, url):
        if self.requests >= self.cap:
            raise SourceError("request budget exhausted")
        u = urlsplit(url)
        if u.scheme != "https" or not u.hostname or u.username or u.password:
            raise SourceError("API endpoints must be HTTPS without embedded credentials")
        if self.last is not None:
            time.sleep(max(0, 60 / self.rpm - (time.monotonic() - self.last)))
        self.last = time.monotonic()
        self.requests += 1

    def get(self, url, params=None, headers=None, payload=None, raw=False):
        self.reserve(url)
        url += ("&" if "?" in url else "?") + urlencode(params) if params else ""
        hdr = {"User-Agent": "IndieMarketHarness/0.1 (bounded research client)",
               "Accept": "application/json", **(headers or {})}
        body = None if payload is None else json.dumps(payload).encode()
        if body is not None:
            hdr["Content-Type"] = "application/json"
        try:
            with build_opener(NoRedirect).open(Request(url, data=body, headers=hdr),
                                               timeout=self.timeout) as response:
                b = response.read(4_000_001)
                if len(b) > 4_000_000:
                    raise SourceError("response exceeded 4 MB limit")
                return b if raw else json.loads(b)
        except HTTPError as e:
            if e.code == 429:
                raise SourceError("HTTP 429 rate limited; stopped, retry in a later run") from None
            raise SourceError(f"HTTP {e.code}; stopped") from None
        except (URLError, TimeoutError, OSError, ValueError):
            raise SourceError("network or response decoding failed") from None


def token(env, required=False):
    val = os.environ.get(env, "") if env else ""
    if required and not val:
        raise SourceError(f"missing credential environment variable {env}")
    return {"Authorization": f"Bearer {val}"} if val else {}


def fetch_page(name, kind, opts, client, window, page, size, cursor):
    lo, hi = window
    if kind == "hn":
        d = client.get("https://hn.algolia.com/api/v1/search_by_date", {
            "tags": opts.get("tags", "show_hn"), "query": opts.get("query", ""),
            "numericFilters": f"created_at_i>={int(lo.timestamp())},created_at_i<{int(hi.timestamp())}",
            "page": page - 1, "hitsPerPage": size})
        rows = [record(name, x.get("objectID"), x.get("title"),
                       f"https://news.ycombinator.com/item?id={x['objectID']}",
                       x.get("story_text"), x.get("created_at"),
                       engagement=(number(x.get("points"), True) or 0) +
                                  (number(x.get("num_comments"), True) or 0))
                for x in d["hits"]]
        return rows, page < d["nbPages"], None
    if kind == "github":
        q = opts.get("query", "topic:saas")
        # GitHub ranges are inclusive; apply a half-open UTC filter again locally.
        q += f" is:public fork:false created:{iso(lo.replace(microsecond=0))}..{iso((hi - timedelta(seconds=1)).replace(microsecond=0))}"
        d = client.get("https://api.github.com/search/repositories", {
            "q": q, "sort": "stars", "order": "desc", "page": page, "per_page": size},
            {"Accept": "application/vnd.github+json", **token(opts.get("token_env", "GITHUB_TOKEN"))})
        if d.get("incomplete_results"):
            raise SourceError("GitHub reported incomplete search results")
        rows = [record(name, x.get("id"), x.get("full_name"), x.get("html_url"),
                       " ".join([x.get("description") or "", *x.get("topics", [])]),
                       x.get("created_at"), engagement=x.get("stargazers_count"))
                for x in d["items"]]
        return rows, page * size < min(d["total_count"], 1000), None
    if kind == "producthunt":
        gql = """query($after:String,$first:Int!,$lo:DateTime!,$hi:DateTime!,$topic:String) {
          posts(first:$first,after:$after,postedAfter:$lo,postedBefore:$hi,topic:$topic,order:NEWEST) {
            nodes { id name tagline url createdAt votesCount commentsCount }
            pageInfo { hasNextPage endCursor }
          }
        }"""
        d = client.get("https://api.producthunt.com/v2/api/graphql",
                       headers=token(opts.get("token_env", "PRODUCT_HUNT_TOKEN"), True),
                       payload={"query": gql, "variables": {"after": cursor, "first": size,
                                "lo": iso(lo), "hi": iso(hi), "topic": opts.get("topic") or None}})
        if d.get("errors"):
            raise SourceError("Product Hunt GraphQL rejected the request")
        p = d["data"]["posts"]
        rows = [record(name, x.get("id"), x.get("name"), x.get("url"), x.get("tagline"),
                       x.get("createdAt"), engagement=(number(x.get("votesCount"), True) or 0) +
                       (number(x.get("commentsCount"), True) or 0)) for x in p["nodes"]]
        return rows, p["pageInfo"]["hasNextPage"], p["pageInfo"]["endCursor"]
    if kind == "trustmrr":
        allowed = {"sort", "category", "teamSize", "fundingStatus", "minMrr", "maxMrr",
                   "minRevenue", "maxRevenue", "minGrowth", "maxGrowth", "onSale"}
        filters = opts.get("filters", {})
        if set(filters) - allowed:
            raise SourceError("unsupported TrustMRR filter")
        d = client.get("https://trustmrr.com/api/v1/startups",
                       {"sort": "growth-desc", **filters, "page": page, "limit": min(10, size)},
                       token(opts.get("token_env", "TRUSTMRR_API_KEY"), True))
        rows = []
        for x in d["data"]:
            rev = x.get("revenue") or {}
            cents = lambda val: val / 100 if (val := number(val, True)) is not None else None
            growth = number(x.get("growth30d"))
            slug = x.get("slug")
            if not slug:
                continue
            rows.append(record(name, slug, x.get("name"),
                               "https://trustmrr.com/startup/" + quote(str(slug), safe=""),
                               x.get("description"), category=x.get("category"),
                               mrr=cents(rev.get("mrr")), revenue=cents(rev.get("last30Days")),
                               growth=growth * 100 if growth is not None else None,
                               basis="payment-provider verified (TrustMRR)"))
        return rows, d["meta"]["hasMore"], None
    if kind == "json":
        params = dict(opts.get("params", {}))
        if opts.get("page_param"):
            params[opts["page_param"]] = page
        if opts.get("size_param"):
            params[opts["size_param"]] = size
        if opts.get("start_param") and opts.get("mode") != "snapshot":
            params[opts["start_param"]] = iso(lo)
        if opts.get("end_param") and opts.get("mode") != "snapshot":
            params[opts["end_param"]] = iso(hi)
        d = client.get(opts["url"], params, token(opts.get("token_env")))
        values = at(d, opts.get("items_path", ""))
        if not isinstance(values, list):
            raise SourceError("items_path is not a list")
        rows = [mapped(name, x, opts.get("fields", {})) for x in values]
        more = bool(at(d, opts["more_path"], False)) if opts.get("more_path") else len(values) >= size
        return rows, bool(opts.get("page_param") and more), None
    raise SourceError("unsupported paged collector")


def at(obj, path, default=None):
    if not path:
        return obj
    for key in path.split("."):
        if not isinstance(obj, dict) or key not in obj:
            return default
        obj = obj[key]
    return obj


def mapped(name, x, fields):
    get = lambda field: at(x, fields.get(field, field))
    return record(name, get("id"), get("title"), get("url"), get("description"),
                  get("date"), get("category"), get("engagement"), get("mrr_usd"),
                  get("revenue_30d_usd"), get("revenue_growth_30d_pct"),
                  "imported; not independently verified")


def file_rows(name, opts, root):
    p = (root / opts["path"]).resolve()
    if not p.is_file() or p.stat().st_size > 4_000_000:
        raise SourceError("import file unavailable or exceeds 4 MB")
    if p.suffix.lower() == ".csv":
        with p.open(newline="", encoding="utf-8-sig") as f:
            data = list(csv.DictReader(f))
    else:
        data = at(json.loads(p.read_text(encoding="utf-8")), opts.get("items_path", ""))
    if not isinstance(data, list):
        raise SourceError("import items must be a list")
    return [mapped(name, x, opts.get("fields", {})) for x in data]


def rss_rows(name, opts, client):
    raw = client.get(opts["url"], headers={"Accept": "application/rss+xml, application/atom+xml, application/xml"}, raw=True)
    if b"<!DOCTYPE" in raw.upper() or b"<!ENTITY" in raw.upper():
        raise SourceError("feed contains unsupported XML declarations")
    tree = ET.fromstring(raw)
    rows = []
    for item in [*tree.findall(".//item"), *tree.findall(".//{*}entry")]:
        def val(*tags):
            for tag in tags:
                node = item.find(tag)
                if node is not None:
                    return node.text or node.get("href", "")
            return ""
        rows.append(record(name, val("guid", "{*}id"), val("title", "{*}title"),
                           val("link", "{*}link"), val("description", "{*}summary"),
                           val("pubDate", "{*}published", "{*}updated")))
    return rows


TRUSTMRR_DISCOVERY_URL = "https://trustmrr.com/api/ai/discovery"
TRUSTMRR_GROUPS = ("recentlyAddedStartups", "fastestGrowingStartups")


def trustmrr_discovery_rows(name, client):
    """One official public AI-discovery response; no pagination or scraping.

    The public endpoint uses USD and percentage points, unlike the authenticated
    v1 API (cents and decimal growth). No founder, sale, icon or contact fields
    are captured. Group membership is kept to make selection bias visible.
    """
    data = client.get(TRUSTMRR_DISCOVERY_URL)
    if not isinstance(data, dict) or any(not isinstance(data.get(k), list)
                                         for k in TRUSTMRR_GROUPS):
        raise SourceError("unexpected TrustMRR discovery schema")
    grouped = {}
    memberships = {}
    for key in TRUSTMRR_GROUPS:
        group = data[key]
        if len(group) > 25:
            raise SourceError("TrustMRR discovery exceeded documented group size")
        grouped[key] = []
        for item in group:
            if not isinstance(item, dict):
                raise SourceError("invalid TrustMRR discovery record")
            slug = item.get("slug")
            if not isinstance(slug, str) or not slug.strip() or item.get("stealthMode") is True:
                continue
            rev = item.get("revenue")
            if not isinstance(rev, dict):
                rev = {}
            row = record(name, slug, item.get("name"),
                         "https://trustmrr.com/startup/" + quote(slug, safe=""),
                         item.get("description"), category=item.get("category"),
                         mrr=rev.get("mrr"), revenue=rev.get("last30Days"),
                         growth=item.get("growth30d"),
                         basis="payment-provider verified (TrustMRR public discovery)")
            if row:
                memberships.setdefault(row["id"], set()).add(key)
                grouped[key].append(row)
    # Interleave the two selections before applying a user-configured record cap.
    rows = []
    for idx in range(25):
        for key in TRUSTMRR_GROUPS:
            if idx < len(grouped[key]):
                row = grouped[key][idx]
                row["discovery_groups"] = ", ".join(k for k in TRUSTMRR_GROUPS if k in memberships[row["id"]])
                rows.append(row)
    return rows


def collect(name, opts, settings, windows, root):
    kind = opts["kind"]
    limit = opts.get("limit", settings["records_per_source"])
    budget = opts.get("max_requests", settings.get("mcp_requests_per_source", 5)
                      if kind == "producthunt_mcp" else settings["requests_per_source"])
    rpm = min(opts.get("rpm", 10), 10 if kind in {"trustmrr", "trustmrr_discovery"} else 60)
    client = Client(budget, rpm, settings["timeout_seconds"])
    status = {"source": name, "kind": kind, "status": "ok", "requests": 0,
              "records": 0, "sample_limited": False, "note": "", "windows": {}}
    output, seen = [], set()
    try:
        if kind == "trustmrr_discovery":
            limit, client.cap = min(limit, 50), 1
        if kind == "trustmrr":
            if opts.get("permission_confirmed") is not True:
                raise SourceError("TrustMRR prior written AI/data-use permission not confirmed")
            # Deliberately keep a small private sample rather than reconstruct a directory.
            limit, client.cap = min(limit, 30), min(client.cap, 3)
        if kind == "producthunt" and opts.get("usage_confirmed") is not True:
            raise SourceError("Product Hunt usage/permission not confirmed")
        def append(rows, cap, window_name, lo=None, hi=None):
            count = 0
            for row in rows:
                if row is None or row["id"] in seen:
                    continue
                ts = date(row["date"])
                if lo is not None and (not ts or not lo <= ts < hi):
                    continue
                if count >= cap:
                    status["sample_limited"] = True
                    break
                seen.add(row["id"])
                row["window"] = window_name
                output.append(row)
                count += 1
            return count
        if kind == "producthunt_mcp":
            from producthunt_mcp import collect_leaderboard
            # The collector uses a fixed official endpoint and never invokes
            # account, launch-writing, or arbitrary server tools.
            status["sample_limited"] = True
            status["note"] = "MCP daily leaderboard sample; not all launches"
            for win, bounds, rows, sampled_day in collect_leaderboard(name, opts, client, windows, limit):
                status["windows"].setdefault(win, 0)
                status.setdefault("sampled_days", {}).setdefault(win, []).append(sampled_day)
                status["windows"][win] += append(rows, (limit + (win == "recent")) // 2 - status["windows"][win],
                                                 win, *bounds)
            status["note"] += "; Pacific dates represented at local noon; points/votes only"
        elif kind == "trustmrr_discovery":
            status["sample_limited"] = True
            status["note"] = ("Official public discovery; recent additions + fastest-growing active startups; "
                              "selected, growth-biased current snapshot, not launches or market-wide growth")
            rows = trustmrr_discovery_rows(name, client)
            status["windows"]["snapshot"] = append(rows, limit, "snapshot")
        elif kind in {"file", "rss"}:
            rows = file_rows(name, opts, root) if kind == "file" else rss_rows(name, opts, client)
            rows = sorted([r for r in rows if r], key=lambda r: r["date"] or "", reverse=True)
            for win, (lo, hi) in windows.items():
                status["windows"][win] = append(rows, limit // 2 if win == "previous" else (limit + 1) // 2,
                                                 win, lo, hi)
            # Undated imports/feeds are snapshots, not launch events.
            status["windows"]["snapshot"] = append([r for r in rows if not r["date"]],
                                                      max(0, limit - len(output)), "snapshot")
        else:
            snapshot_mode = kind == "trustmrr" or (kind == "json" and opts.get("mode") == "snapshot")
            runs = {"snapshot": next(iter(windows.values()))} if snapshot_mode else windows
            for idx, (win, bounds) in enumerate(runs.items()):
                count, cursor = 0, None
                quota = limit if snapshot_mode else (limit + (1 if idx == 0 else 0)) // 2
                req_quota = client.cap if snapshot_mode else (client.cap + (1 if idx == 0 else 0)) // 2
                size = min(10 if kind == "trustmrr" else 50, quota)
                more = True
                status["windows"][win] = 0
                for page in range(1, req_quota + 1):
                    if count >= quota or not more or size == 0:
                        break
                    rows, more, cursor = fetch_page(name, kind, opts, client, bounds, page, size, cursor)
                    count += append(rows, quota-count, win, *(bounds if win != "snapshot" else (None, None)))
                    status["windows"][win] = count
                if more:
                    status["sample_limited"] = True
    except (SourceError, KeyError, ValueError, OSError, TypeError, AttributeError, ET.ParseError) as exc:
        status["status"] = "partial" if output else "error"
        status["note"] = str(exc) if isinstance(exc, SourceError) else "invalid source response or configuration"
    status["requests"], status["records"] = client.requests, len(output)
    return output, status
