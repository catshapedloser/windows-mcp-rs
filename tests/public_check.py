import json, sys, time, mcpclient as m
base = sys.argv[1]
out = {}
for p in ["/.well-known/oauth-authorization-server", "/.well-known/oauth-protected-resource", "/.well-known/oauth-protected-resource/mcp"]:
    st, h, b = m.req("GET", base + p); out[p] = st
    if st == 200 and "authorization-server" in p: out["issuer"] = json.loads(b)["issuer"]
st, h, b = m.req("POST", base + "/mcp", b"{}", {"Content-Type": "application/json"}); out["unauth_mcp_status"] = st
out["www_authenticate"] = h.get("WWW-Authenticate") or h.get("www-authenticate")
meta, tok = m.oauth_token(base)
c = m.Client(base, tok); out["serverInfo"] = c.init()["serverInfo"]
st, res, n = c.rpc("tools/list", {}); out["tools"] = len(res["result"]["tools"])
out["tools_match_baseline"] = res["result"] == json.load(open("../baseline/tools_list.json"))
t = time.perf_counter(); r, n = c.call("Snapshot", {"use_vision": False}); out["snapshot_ms"] = round((time.perf_counter()-t)*1000); out["snapshot_ok"] = not r["result"].get("isError")
t = time.perf_counter(); r, n = c.call("Snapshot", {"use_dom": True}); out["dom_ms"] = round((time.perf_counter()-t)*1000); out["dom_ok"] = not r["result"].get("isError")
print(json.dumps(out, indent=2))
