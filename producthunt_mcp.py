"""Read-only Streamable HTTP client for Product Hunt's official public MCP.

No OAuth secrets, no model calls, no account access, no launch-writing tools.
The live tool catalogue determines which supported leaderboard name to use.
"""
from __future__ import annotations

import json
import math
import re
import time
from datetime import datetime, time as clock, timedelta
from urllib.error import HTTPError, URLError
from urllib.parse import quote, urlsplit
from urllib.request import Request, build_opener
from zoneinfo import ZoneInfo

from sources import SourceError, NoRedirect, record, safe_url, number

URL = "https://mcp.producthunt.com/mcp"
VERSIONS = {"2025-03-26", "2025-06-18", "2025-11-25"}
LEADERBOARD = ("get_product_leaderboard", "get_leaderboard")
MAX_BYTES = 4_000_000


class PublicMCP:
    def __init__(self, budget):
        self.budget = budget
        self.version = None
        self.session = None
        self.next_id = 0

    def _decode(self, response, expected_id):
        if expected_id is None:
            return None
        if response.headers.get("Content-Type", "").lower().startswith("text/event-stream"):
            # Return on matching response rather than waiting for an SSE connection to close.
            seen = 0
            chunks = []
            deadline = time.monotonic() + self.budget.timeout
            while time.monotonic() < deadline:
                raw = response.readline(MAX_BYTES - seen + 1)
                seen += len(raw)
                if seen > MAX_BYTES:
                    raise SourceError("MCP response exceeded 4 MB")
                if not raw:
                    break
                line = raw.decode("utf-8").rstrip("\r\n")
                if not line:
                    if chunks:
                        data = json.loads("\n".join(chunks))
                        if isinstance(data, dict) and data.get("id") == expected_id:
                            return data
                        chunks = []
                elif line.startswith("data:"):
                    chunks.append(line[5:].lstrip(" "))
            raise SourceError("MCP stream ended without the matching response")
        raw = response.read(MAX_BYTES + 1)
        if len(raw) > MAX_BYTES:
            raise SourceError("MCP response exceeded 4 MB")
        return json.loads(raw)

    def rpc(self, method, params, notify=False):
        # The request budget includes initialize, initialized, tools/list, and calls.
        self.budget.reserve(URL)
        self.next_id += 1
        request = {"jsonrpc": "2.0", "method": method, "params": params}
        req_id = None if notify else self.next_id
        if not notify:
            request["id"] = req_id
        headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream",
                   "User-Agent": "IndieMarketHarness/0.2 (bounded research client)"}
        if self.version:
            headers["MCP-Protocol-Version"] = self.version
        if self.session:
            headers["Mcp-Session-Id"] = self.session
        try:
            with build_opener(NoRedirect).open(Request(URL, data=json.dumps(request).encode(),
                                                       headers=headers), timeout=self.budget.timeout) as response:
                if method == "initialize":
                    self.session = response.headers.get("Mcp-Session-Id")
                d = self._decode(response, req_id)
        except HTTPError as e:
            if e.code in (401, 403):
                raise SourceError("Product Hunt MCP denied public access; sign in through its official OAuth-capable host") from None
            if e.code == 429:
                raise SourceError("Product Hunt MCP HTTP 429 rate limited; stopped") from None
            raise SourceError(f"Product Hunt MCP HTTP {e.code}; stopped") from None
        except (URLError, TimeoutError, OSError, ValueError):
            raise SourceError("Product Hunt MCP network or response decoding failed") from None
        if notify:
            return None
        if not isinstance(d, dict) or d.get("jsonrpc") != "2.0" or d.get("id") != req_id:
            raise SourceError("MCP returned an invalid JSON-RPC response")
        if "error" in d:
            raise SourceError("MCP JSON-RPC request rejected")
        if not isinstance(d.get("result"), dict):
            raise SourceError("MCP response has no result object")
        return d["result"]

    def discover_leaderboard(self):
        result = self.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                         "clientInfo": {"name": "indie-market-radar", "version": "0.2.0"}})
        version = result.get("protocolVersion")
        if version not in VERSIONS:
            raise SourceError("unsupported negotiated MCP protocol version")
        if "tools" not in result.get("capabilities", {}):
            raise SourceError("MCP server did not advertise tools")
        self.version = version
        self.rpc("notifications/initialized", {}, notify=True)
        cursor = None
        seen_cursors = set()
        # Limit catalog lookup and leave room for both comparison windows.
        while self.budget.cap - self.budget.requests >= 3:
            page = self.rpc("tools/list", {"cursor": cursor} if cursor else {})
            tools = page.get("tools")
            if not isinstance(tools, list):
                raise SourceError("MCP tool catalogue is malformed")
            for allowed in LEADERBOARD:
                t = next((t for t in tools if isinstance(t, dict) and t.get("name") == allowed), None)
                if t is None:
                    continue
                if t.get("annotations", {}).get("readOnlyHint") is False:
                    raise SourceError("leaderboard tool did not advertise read-only behavior")
                schema = t.get("inputSchema", {})
                properties = schema.get("properties", {})
                if not isinstance(properties, dict) or "date" not in properties:
                    raise SourceError("unsupported leaderboard input schema: date is unavailable")
                if set(schema.get("required", [])) - {"date", "limit"}:
                    raise SourceError("unsupported leaderboard required fields")
                return allowed, properties.get("limit")
            cursor = page.get("nextCursor")
            if not cursor or cursor in seen_cursors:
                break
            seen_cursors.add(cursor)
        raise SourceError("no supported read-only leaderboard tool discovered; inspect the official tool catalogue")

    def leaderboard(self, tool, limit_schema, day, limit):
        if tool not in LEADERBOARD:
            raise SourceError("tool is not on the read-only allowlist")
        args = {"date": day.isoformat()}
        if isinstance(limit_schema, dict):
            upper = number(limit_schema.get("maximum"), True)
            lower = number(limit_schema.get("minimum"), True)
            limit = min(limit, math.floor(upper)) if upper is not None else limit
            if limit < 1 or (lower is not None and limit < lower):
                raise SourceError("leaderboard limit is outside the advertised schema")
            args["limit"] = limit
        result = self.rpc("tools/call", {"name": tool, "arguments": args})
        if result.get("isError"):
            raise SourceError("MCP leaderboard call returned an error; inspect connection/permissions")
        return extract_rows(result)[:limit]


def _rows(value, depth=0):
    if depth > 6:
        return None
    if isinstance(value, list):
        return value if all(isinstance(item, dict) for item in value) else None
    if not isinstance(value, dict):
        return None
    for key in ("products", "launches", "leaderboard", "items", "results", "entries",
                "ranked_products", "ranked_launches", "data", "rankings", "posts", "nodes"):
        if key in value:
            found = _rows(value[key], depth+1)
            if found is not None:
                return found
    return None


def extract_rows(result):
    """Structured content only; no LLM parsing or made-up fields from prose."""
    rows = _rows(result.get("structuredContent"))
    if rows is not None:
        return rows
    for block in result.get("content", []):
        if isinstance(block, dict) and block.get("type") == "text":
            text = block.get("text", "").strip()
            try:
                candidate = json.loads(text)
            except (TypeError, ValueError):
                # Some servers put an exact JSON object in a fenced block.
                match = re.search(r"```(?:json)?\s*([\s\S]*?)\s*```", text)
                if not match:
                    continue
                try:
                    candidate = json.loads(match.group(1))
                except ValueError:
                    continue
            rows = _rows(candidate)
            if rows is not None:
                return rows
    raise SourceError("MCP leaderboard did not return a supported structured product list")


def _field(objects, *keys):
    for obj in objects:
        for key in keys:
            v = obj.get(key)
            if v is not None and v != "":
                return v
    return None


def normalize(name, item, day):
    launch = item.get("launch") or item.get("ranked_launch") or item.get("post") or {}
    launch = launch if isinstance(launch, dict) else {}
    product = item.get("product") or launch.get("product") or {}
    product = product if isinstance(product, dict) else {}
    parts = (launch, item, product)
    title = _field(parts, "name", "title", "launch_name", "product_name", "productName")
    product_slug = _field((item, launch), "product_slug", "productSlug") or product.get("slug")
    launch_slug = _field((launch,), "slug", "launch_slug") or item.get("launch_slug")
    # Prefer actual Product Hunt URLs; the canonical product page is a documented fallback
    # only when the response provides a product slug.
    link = None
    for obj in parts:
        for key in ("product_hunt_url", "producthunt_url", "launch_url", "url", "product_url"):
            u = safe_url(obj.get(key))
            if u and urlsplit(u).hostname in {"www.producthunt.com","producthunt.com"}:
                link = u
                break
        if link:
            break
    if not link and isinstance(product_slug, str) and product_slug:
        link = "https://www.producthunt.com/products/" + quote(product_slug, safe="")
        if isinstance(launch_slug, str) and launch_slug:
            link += "/launches/" + quote(launch_slug, safe="")
    desc = _field(parts, "tagline", "description", "summary", "launch_tagline", "product_tagline") or ""
    category = _field(parts, "category", "categories", "topics")
    if isinstance(category, list):
        names = [str(v.get("name") or v.get("slug") or "") if isinstance(v, dict) else str(v) for v in category]
        desc = f"{desc} {' '.join(names)}"
        category = names[0] if names else None
    elif isinstance(category, dict):
        category = category.get("slug") or category.get("name")
    votes = _field(parts, "points", "votes_count", "votesCount", "upvotes", "votes")
    ident = _field((launch, item), "launch_id", "launchId", "id") or launch_slug or product_slug or link
    # Use the leaderboard day, not a fabricated exact product release timestamp.
    marker = datetime.combine(day, clock(12), ZoneInfo("America/Los_Angeles"))
    return record(name, f"{day.isoformat()}:{ident}", title, link, desc, marker,
                  category=category or "", engagement=votes, date_precision="leaderboard_day_pacific")


def complete_days(bounds):
    """Pacific calendar days wholly contained in a UTC half-open interval."""
    lo, hi = bounds
    zone = ZoneInfo("America/Los_Angeles")
    day = lo.astimezone(zone).date()
    last = hi.astimezone(zone).date()
    out = []
    while day <= last:
        start = datetime.combine(day, clock.min, zone)
        end = datetime.combine(day + timedelta(days=1), clock.min, zone)
        if lo <= start and end <= hi:
            out.append(day)
        day += timedelta(days=1)
    return out


def choose_days(days, count):
    if count == 1:
        return [days[-1]]
    return [days[i * (len(days)-1) // (count-1)] for i in range(count)]


def collect_leaderboard(name, opts, client, windows, record_limit):
    """Yield paired completed-day samples without exceeding request/record caps."""
    days = {win: complete_days(bounds) for win,bounds in windows.items()}
    if not all(days.values()):
        raise SourceError("need at least one complete Pacific calendar day in each window; increase --days")
    mcp = PublicMCP(client)
    tool, limit_schema = mcp.discover_leaderboard()
    pairs = min((client.cap-client.requests)//2, min(map(len, days.values())), record_limit//2)
    if pairs < 1:
        raise SourceError("MCP budget must reserve at least one leaderboard call per window")
    per_day = min(opts.get("items_per_day", 8), record_limit//2//pairs)
    selected = {win: choose_days(values, pairs) for win,values in days.items()}
    # Interleave windows: failures clearly mark coverage partial rather than hiding them.
    for idx in range(pairs):
        for win, bounds in windows.items():
            day = selected[win][idx]
            raw = mcp.leaderboard(tool, limit_schema, day, per_day)
            rows = [normalize(name, x, day) for x in raw]
            if raw and any(r is None for r in rows):
                raise SourceError("MCP leaderboard contains rows without usable names/Product Hunt citation URLs")
            yield win, bounds, rows, day.isoformat()


if __name__ == "__main__":
    import argparse
    from sources import Client
    parser = argparse.ArgumentParser(description="Check public Product Hunt MCP connectivity (no account access).")
    parser.add_argument("--probe", action="store_true", required=True)
    args = parser.parse_args()
    try:
        transport = Client(5, 30, 20)
        mcp = PublicMCP(transport)
        tool, limit_schema = mcp.discover_leaderboard()
        print(json.dumps({"server": URL, "protocol": mcp.version, "read_tool": tool,
                          "limit_schema": limit_schema, "requests": transport.requests}, indent=2))
    except (SourceError, TypeError, ValueError, KeyError, AttributeError) as exc:
        parser.exit(2, f"MCP probe failed: {exc}\n")
