"""Minimal stdlib MCP Streamable-HTTP + OAuth PKCE client for parity tests and benchmarks."""
import base64, hashlib, json, os, re, secrets, sys, time, urllib.parse, urllib.request, urllib.error, ssl
import http.client as httplib

def _cfg_path():
    if os.environ.get("MCP_CONFIG"): return os.environ["MCP_CONFIG"]
    for p in ("~/.windows-mcp/config.toml", "~/.mac-mcp/config.toml"):
        if os.path.exists(os.path.expanduser(p)): return os.path.expanduser(p)
    return os.path.expanduser("~/.windows-mcp/config.toml")

def _load_cfg(text):
    try:
        import tomllib
        return tomllib.loads(text)
    except ImportError:  # Python < 3.11 (macOS system python): flat [table] key = value parser
        out, cur = {}, None
        for line in text.splitlines():
            line = line.strip()
            m = re.match(r"^\[([^\]]+)\]$", line)
            if m: cur = out.setdefault(m.group(1), {}); continue
            m = re.match(r'^([A-Za-z0-9_]+)\s*=\s*"?([^"]*)"?\s*$', line)
            if m and cur is not None: cur[m.group(1)] = m.group(2)
        return out

CFG = _load_cfg(open(_cfg_path(), encoding="utf-8-sig").read())
CID = CFG["security"]["oauth_client_id"]; SEC = CFG["security"]["oauth_client_secret"]

class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *a, **k): return None

def req(method, url, body=None, headers=None, timeout=60):
    req = urllib.request.Request(url, data=body, method=method, headers=headers or {})
    op = urllib.request.build_opener(NoRedirect)
    try:
        r = op.open(req, timeout=timeout)
        return r.status, dict(r.headers), r.read()
    except urllib.error.HTTPError as e:
        return e.code, dict(e.headers), e.read()

def oauth_token(base, redirect="http://127.0.0.1:53682/callback"):
    st, _, b = req("GET", base + "/.well-known/oauth-authorization-server")
    assert st == 200, (st, b)
    meta = json.loads(b)
    # Endpoints may advertise an internal issuer (stock server); always call them on `base`.
    auth_ep = base + urllib.parse.urlparse(meta["authorization_endpoint"]).path
    tok_ep = base + urllib.parse.urlparse(meta["token_endpoint"]).path
    verifier = secrets.token_urlsafe(48)
    chal = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).rstrip(b"=").decode()
    state = secrets.token_urlsafe(8)
    q = urllib.parse.urlencode(dict(response_type="code", client_id=CID, redirect_uri=redirect,
                                    code_challenge=chal, code_challenge_method="S256", state=state))
    st, h, b = req("GET", f"{auth_ep}?{q}")
    assert st in (302, 303), (st, b)
    loc = h.get("Location") or h.get("location")
    qs = urllib.parse.parse_qs(urllib.parse.urlparse(loc).query)
    assert qs["state"][0] == state
    form = urllib.parse.urlencode(dict(grant_type="authorization_code", code=qs["code"][0], code_verifier=verifier,
                                       client_id=CID, client_secret=SEC, redirect_uri=redirect)).encode()
    st, _, b = req("POST", tok_ep, form, {"Content-Type": "application/x-www-form-urlencoded"})
    assert st == 200, (st, b)
    return meta, json.loads(b)["access_token"]

def parse_body(h, b):
    ct = (h.get("Content-Type") or h.get("content-type") or "")
    txt = b.decode("utf-8", "replace")
    if "text/event-stream" in ct:
        out = None
        for line in txt.splitlines():
            if line.startswith("data:"):
                d = line[5:].strip()
                if d: out = json.loads(d)
        return out
    return json.loads(txt) if txt.strip() else None

class Client:
    def __init__(self, base, token):
        self.base, self.token, self.sid, self.n = base, token, None, 0
        u = urllib.parse.urlparse(base)
        self.conn_args = (u.hostname, u.port or (443 if u.scheme == "https" else 80), u.scheme == "https")
        self._conn = None
    def _c(self):
        if self._conn is None:
            h, p, s = self.conn_args
            self._conn = httplib.HTTPSConnection(h, p, timeout=120) if s else httplib.HTTPConnection(h, p, timeout=120)
        return self._conn
    def rpc(self, method, params=None, notify=False):
        self.n += 1
        msg = {"jsonrpc": "2.0", "method": method}
        if params is not None: msg["params"] = params
        if not notify: msg["id"] = self.n
        hd = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream",
              "Authorization": f"Bearer {self.token}", "Accept-Encoding": "identity"}
        if self.sid: hd["Mcp-Session-Id"] = self.sid
        for attempt in range(2):
            try:
                c = self._c(); c.request("POST", "/mcp", json.dumps(msg).encode(), hd)
                r = c.getresponse(); b = r.read(); h = dict(r.getheaders()); break
            except (httplib.HTTPException, ConnectionError, OSError):
                self._conn = None
                if attempt: raise
        sid = h.get("mcp-session-id") or h.get("Mcp-Session-Id")
        if sid: self.sid = sid
        if notify: return r.status, None, len(b)
        return r.status, parse_body(h, b), len(b)
    def init(self):
        st, res, _ = self.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                             "clientInfo": {"name": "parity-bench", "version": "1"}})
        assert st == 200 and "result" in res, (st, res)
        self.rpc("notifications/initialized", notify=True)
        return res["result"]
    def call(self, name, args):
        st, res, n = self.rpc("tools/call", {"name": name, "arguments": args})
        assert st == 200, (st, res)
        return res, n
