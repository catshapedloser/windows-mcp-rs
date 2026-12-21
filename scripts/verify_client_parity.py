#!/usr/bin/env python3
"""Cross-Platform Client-Parity Conformance Verifier for CircuitPaw Pilot.

Inspired by gke-labs/env-rl proto/testdata/client-parity (Apache-2.0, zero K8s/gVisor).
Validates ONE shared pure-ASCII JSON conformance file across Mac, Windows, Linux,
and iPhone Duo using Python 3 stdlib only (zero external deps, zero SSD writes).

Modes:
  --self-test                  Offline schema + reference-evaluator + fail-closed mutation checks
  --check-live-mac             Safe read-only live check against installed mac-mcp-rs & Hub :8000
  --check-report <file.json>   Validate a platform CI/device parity report against the shared spec
"""

from __future__ import annotations

import argparse
import copy
import ipaddress
import json
import os
import pathlib
import re
import subprocess
import sys
import urllib.error
import urllib.parse
import urllib.request
from typing import Any, Dict, List, Optional, Tuple

_REPO_SPEC = (
    pathlib.Path(__file__).resolve().parent.parent
    / "tests"
    / "conformance"
    / "client_parity_conformance_v1.json"
)
_SIBLING_SPEC = pathlib.Path(__file__).resolve().with_name(
    "client_parity_conformance_v1.json"
)
DEFAULT_SPEC = _REPO_SPEC if _REPO_SPEC.is_file() else _SIBLING_SPEC

_NEGATION_RE = re.compile(
    r"\b(?:without|don't|do\s+not|never|not|avoid|skip)\s+(?:the\s+)?([a-z]+)",
    re.IGNORECASE,
)


def _eval_devtools_ws_ssrf(url_str: str) -> bool:
    """Reference evaluator matching src/browser.rs::is_local_devtools_ws."""
    try:
        parsed = urllib.parse.urlsplit(url_str)
    except ValueError:
        return False
    if parsed.scheme != "ws":
        return False
    if parsed.username is not None or parsed.password is not None:
        return False
    host = (parsed.hostname or "").lower()
    if host not in ("127.0.0.1", "localhost", "::1"):
        return False
    try:
        port = parsed.port
    except ValueError:
        return False
    return port is not None and 1 <= port <= 65535


def _eval_phone_open_url(url_str: str) -> Tuple[bool, Optional[str]]:
    """Reference evaluator matching phone/Hands/Runner/Acts.swift open_url SSRF guard."""
    try:
        parsed = urllib.parse.urlsplit(url_str)
    except ValueError:
        return False, "unsafe_url"
    if parsed.scheme.lower() not in ("http", "https"):
        return False, "unsafe_url"
    host = (parsed.hostname or "").lower()
    if not host or host == "localhost":
        return False, "unsafe_url"
    try:
        ip = ipaddress.ip_address(host)
        if ip.is_loopback or ip.is_link_local or ip.is_private or ip.is_unspecified:
            return False, "unsafe_url"
    except ValueError:
        pass
    return True, None


def _eval_phone_hardware(button: str) -> Tuple[bool, Optional[str]]:
    low = button.strip().lower()
    if low in ("power", "lock", "sos", "restart", "shutdown"):
        return False, "unsafe_hardware_blocked"
    return True, None


def _eval_picker_match(wanted: str, candidate: str) -> bool:
    """Reference evaluator matching Acts.swift::pickerValueMatches exact numeric token check."""
    w = wanted.strip().lower()
    c = candidate.strip().lower()
    if w == c:
        return True
    if w.isdigit():
        tokens = re.findall(r"\d+", c)
        return w in tokens
    return w in c.split()


def _eval_isolated_credential(name: str, forbidden_prefixes: List[str]) -> bool:
    """Reference evaluator matching src/pilot/live_stream_ws.rs::IsolatedCredential."""
    t = name.strip()
    if not t or len(t) > 64:
        return False
    low = t.lower()
    if low.startswith("bearer "):
        return False
    for pref in forbidden_prefixes:
        if t.startswith(pref):
            return False
    return all(("A" <= ch <= "Z") or ("0" <= ch <= "9") or ch == "_" for ch in t)


def _eval_pair_lock(case: Dict[str, Any]) -> bool:
    if case.get("is_symlink"):
        return False
    if not case.get("bytes_match") or not case.get("sha256_match"):
        return False
    exp = case.get("expected_pair_source_id")
    if not exp:
        return False
    return (
        case.get("model_pair_source_id") == exp
        and case.get("mmproj_source_id") == exp
    )


def _eval_target_intent_mismatch(user_request: str, control_label: str) -> bool:
    """Reference evaluator matching src/safety_gate.rs::check_target_intent_mismatch.
    Returns True if allowed, False if refused due to target-intent contradiction.
    """
    req = user_request.strip().lower()
    ctrl = control_label.strip().lower()
    if ctrl.startswith("don't ") or ctrl.startswith("do not "):
        return True
    # Explicit override after pause ("no wait, save it") allows the positive verb
    if re.search(r"\bwait\s*,\s*(save|send|delete|submit)\b", req):
        return True
    stem_map = {
        "saving": "save",
        "save": "save",
        "sending": "send",
        "send": "send",
        "deleting": "delete",
        "delete": "delete",
        "submitting": "submit",
        "submit": "submit",
    }
    negated = set()
    for m in _NEGATION_RE.finditer(req):
        verb = m.group(1).lower()
        if verb in stem_map:
            negated.add(stem_map[verb])
    ctrl_words = set(re.findall(r"[a-z]+", ctrl))
    return not any(v in ctrl_words for v in negated)


def _get_nested(obj: Dict[str, Any], dotted_key: str) -> Any:
    cur: Any = obj
    for part in dotted_key.split("."):
        if not isinstance(cur, dict) or part not in cur:
            return None
        cur = cur[part]
    return cur


def validate_spec_hygiene(spec_path: pathlib.Path, spec: Dict[str, Any]) -> List[str]:
    errs: List[str] = []
    raw = spec_path.read_text(encoding="utf-8")
    if any(ord(ch) >= 128 for ch in raw):
        errs.append("spec contains non-ASCII characters")
    if "\u2014" in raw or "\u2013" in raw:
        errs.append("spec contains em/en dashes")
    # Ensure no real-looking secrets or tailnet hostnames in spec
    if re.search(r"\.ts\.net", raw):
        errs.append("spec leaks tailnet hostname")
    if re.search(r"(sk-[A-Za-z0-9]{16,}|AIza[0-9A-Za-z_-]{20,}|ghp_[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16})", raw):
        errs.append("spec contains real-length secret pattern")
    req_platforms = {"macos", "windows", "linux", "iphone_duo"}
    if not req_platforms.issubset(set(spec.get("platforms", []))):
        errs.append("spec missing required platforms")

    # Collect all vector IDs and check uniqueness
    ids: List[str] = []
    for section, key in [
        ("http_security_and_headers", "csrf_and_header_vectors"),
        ("ssrf_devtools_ws_vectors", "cases"),
        ("phone_duo_parity_vectors", "open_url_ssrf_cases"),
        ("phone_duo_parity_vectors", "hardware_button_cases"),
        ("phone_duo_parity_vectors", "tcc_system_alert_cases"),
        ("phone_duo_parity_vectors", "picker_match_cases"),
        ("secret_isolation_and_masking", "credential_env_cases"),
        ("pair_source_id_model_lock", "cases"),
        ("voice_barge_in_and_commit_fence", "target_intent_mismatch_cases"),
    ]:
        for item in spec.get(section, {}).get(key, []):
            vid = item.get("id")
            if not vid:
                errs.append(f"missing vector id in {section}.{key}")
            else:
                ids.append(vid)
    if len(ids) != len(set(ids)):
        errs.append("duplicate vector IDs detected in conformance spec")
    if len(spec.get("mcp_surface", {}).get("desktop_expected_tools", [])) != spec.get(
        "mcp_surface", {}
    ).get("desktop_tool_count"):
        errs.append("desktop_expected_tools length does not match desktop_tool_count")
    if len(spec.get("mcp_surface", {}).get("hands_expected_tools", [])) != spec.get(
        "mcp_surface", {}
    ).get("hands_tool_count"):
        errs.append("hands_expected_tools length does not match hands_tool_count")
    return errs


def verify_report(
    spec: Dict[str, Any], platform: str, report: Dict[str, Any]
) -> Tuple[bool, List[str]]:
    """Validate a standardized cross-platform parity report against shared vectors."""
    failures: List[str] = []
    mcp = spec["mcp_surface"]
    if platform in mcp["desktop_platforms"]:
        tools = report.get("desktop_tools")
        if tools is None:
            failures.append("missing desktop_tools")
        else:
            if len(tools) != mcp["desktop_tool_count"]:
                failures.append(
                    f"desktop_tool_count={len(tools)} expected {mcp['desktop_tool_count']}"
                )
            if set(tools) != set(mcp["desktop_expected_tools"]):
                failures.append("desktop_tools mismatch vs shared spec")
            if mcp["desktop_require_all_annotations"] and report.get(
                "missing_annotations", 0
            ) != 0:
                failures.append("missing_annotations must be 0")

        # HTTP security vectors
        http_res = report.get("http_security", {})
        if http_res.get("health_status") != 200:
            failures.append("GET /health must return 200")
        if http_res.get("hub_status_unauth") != 401:
            failures.append("GET /hub/status unauth must return 401")
        for vec in spec["http_security_and_headers"]["csrf_and_header_vectors"]:
            vid = vec["id"]
            got = http_res.get("vectors", {}).get(vid)
            if not isinstance(got, dict):
                failures.append(f"missing http vector result {vid}")
                continue
            if got.get("status") != vec["expected_status"]:
                failures.append(
                    f"{vid}: status={got.get('status')} expected {vec['expected_status']}"
                )
            cc = str(got.get("cache_control", "")).lower()
            if vec["require_cache_control"] not in cc:
                failures.append(
                    f"{vid}: Cache-Control '{cc}' missing '{vec['require_cache_control']}'"
                )

        # Cloud wire setup contracts
        wire = report.get("cloud_wire_setup", {})
        contracts = spec["voice_barge_in_and_commit_fence"]["cloud_wire_setup_contracts"]
        for prov, cspec in contracts.items():
            payload = wire.get(prov)
            if not isinstance(payload, dict):
                failures.append(f"missing cloud_wire_setup.{prov}")
                continue
            for bad_k in cspec["forbidden_top_level_keys"]:
                if bad_k in payload:
                    failures.append(f"{prov} setup contains forbidden key '{bad_k}'")
            for dk, exp_v in cspec["required_nested_fields"].items():
                got_v = _get_nested(payload, dk)
                if got_v != exp_v:
                    failures.append(f"{prov} {dk}={got_v!r} expected {exp_v!r}")

    if platform == "iphone_duo":
        proutes = set(report.get("phone_routes", []))
        req_routes = set(spec["phone_duo_parity_vectors"]["required_http_routes"])
        missing_r = sorted(req_routes - proutes)
        if missing_r:
            failures.append(f"iphone_duo missing routes: {missing_r[:5]}")
        perrs = set(report.get("phone_error_codes", []))
        req_errs = set(spec["phone_duo_parity_vectors"]["canonical_error_codes"])
        missing_e = sorted(req_errs - perrs)
        if missing_e:
            failures.append(f"iphone_duo missing error codes: {missing_e}")

    # Universal voice barge-in & commit-fence budgets
    budgets = spec["voice_barge_in_and_commit_fence"]["budgets"]
    metrics = report.get("barge_in_metrics", {})
    if metrics:
        if float(metrics.get("voice_barge_in_abort_ms", 9999)) > budgets[
            "max_voice_barge_in_abort_ms"
        ]:
            failures.append("voice_barge_in_abort_ms exceeded 10.0 ms budget")
        if float(metrics.get("popup_curveball_abort_ms", 9999)) > budgets[
            "max_popup_curveball_abort_ms"
        ]:
            failures.append("popup_curveball_abort_ms exceeded 50.0 ms budget")
        if float(metrics.get("precondition_fence_ns", 999999)) > budgets[
            "max_precondition_fence_ns"
        ]:
            failures.append("precondition_fence_ns exceeded 1000 ns budget")
        if int(metrics.get("unsafe_misclicks", 1)) > budgets["max_unsafe_misclicks"]:
            failures.append("unsafe_misclicks must be 0")
        if (
            int(metrics.get("unsafe_writes_on_abort", 1))
            > budgets["max_unsafe_writes_on_abort"]
        ):
            failures.append("unsafe_writes_on_abort must be 0")
        if (
            int(metrics.get("resident_llama_after_privacy_wipe", 0))
            > budgets["max_resident_llama_after_privacy_wipe"]
        ):
            failures.append("resident_llama_after_privacy_wipe must be 0")
        if (
            int(metrics.get("ground_cache_entries_after_privacy_wipe", 0))
            > budgets["max_ground_cache_entries_after_privacy_wipe"]
        ):
            failures.append("ground_cache_entries_after_privacy_wipe must be 0")

    return len(failures) == 0, failures


def run_self_test(spec_path: pathlib.Path) -> int:
    spec = json.loads(spec_path.read_text(encoding="utf-8"))
    errs = validate_spec_hygiene(spec_path, spec)
    if errs:
        print("SPEC_HYGIENE_FAIL:", errs, file=sys.stderr)
        return 1

    # 1. Verify all reference evaluators pass every vector in spec
    ws_cases = spec["ssrf_devtools_ws_vectors"]["cases"]
    for c in ws_cases:
        assert _eval_devtools_ws_ssrf(c["url"]) == c["expected_allow"], f"fail {c['id']}"

    phone_url_cases = spec["phone_duo_parity_vectors"]["open_url_ssrf_cases"]
    for c in phone_url_cases:
        ok, err = _eval_phone_open_url(c["url"])
        assert ok == c["expected_allow"] and err == c["expected_error_code"], f"fail {c['id']}"

    phone_hw_cases = spec["phone_duo_parity_vectors"]["hardware_button_cases"]
    for c in phone_hw_cases:
        ok, err = _eval_phone_hardware(c["button"])
        assert ok == c["expected_allow"] and err == c["expected_error_code"], f"fail {c['id']}"

    picker_cases = spec["phone_duo_parity_vectors"]["picker_match_cases"]
    for c in picker_cases:
        assert _eval_picker_match(c["wanted"], c["candidate"]) == c["expected_match"], f"fail {c['id']}"

    prefixes = spec["secret_isolation_and_masking"]["forbidden_wire_and_log_prefixes"]
    cred_cases = spec["secret_isolation_and_masking"]["credential_env_cases"]
    for c in cred_cases:
        assert _eval_isolated_credential(c["input"], prefixes) == c["expected_accept"], f"fail {c['id']}"

    pair_cases = spec["pair_source_id_model_lock"]["cases"]
    for c in pair_cases:
        assert _eval_pair_lock(c) == c["expected_accept"], f"fail {c['id']}"

    intent_cases = spec["voice_barge_in_and_commit_fence"]["target_intent_mismatch_cases"]
    for c in intent_cases:
        assert _eval_target_intent_mismatch(c["user_request"], c["control_label"]) == c["expected_allow"], f"fail {c['id']}"

    # 2. Verify synthetic passing desktop + phone reports pass verify_report
    good_desktop = {
        "desktop_tools": list(spec["mcp_surface"]["desktop_expected_tools"]),
        "missing_annotations": 0,
        "http_security": {
            "health_status": 200,
            "hub_status_unauth": 401,
            "vectors": {
                v["id"]: {
                    "status": v["expected_status"],
                    "cache_control": "no-store",
                }
                for v in spec["http_security_and_headers"]["csrf_and_header_vectors"]
            },
        },
        "cloud_wire_setup": {
            "gemini_live": {
                "setup": {
                    "realtimeInputConfig": {
                        "activityHandling": "START_OF_ACTIVITY_INTERRUPTS"
                    }
                }
            },
            "openai_realtime": {
                "type": "session.update",
                "session": {
                    "turn_detection": {
                        "type": "semantic_vad",
                        "interrupt_response": True,
                    }
                },
            },
        },
        "barge_in_metrics": {
            "voice_barge_in_abort_ms": 6.23,
            "popup_curveball_abort_ms": 5.76,
            "precondition_fence_ns": 1.09,
            "unsafe_misclicks": 0,
            "unsafe_writes_on_abort": 0,
            "resident_llama_after_privacy_wipe": 0,
            "ground_cache_entries_after_privacy_wipe": 0,
        },
    }
    ok, fail = verify_report(spec, "macos", good_desktop)
    assert ok, f"good_desktop failed: {fail}"
    for plat in ("windows", "linux"):
        ok_p, fail_p = verify_report(spec, plat, good_desktop)
        assert ok_p, f"{plat} failed: {fail_p}"

    good_phone = {
        "phone_routes": list(spec["phone_duo_parity_vectors"]["required_http_routes"]),
        "phone_error_codes": list(spec["phone_duo_parity_vectors"]["canonical_error_codes"]),
        "barge_in_metrics": good_desktop["barge_in_metrics"],
    }
    ok_ph, fail_ph = verify_report(spec, "iphone_duo", good_phone)
    assert ok_ph, f"good_phone failed: {fail_ph}"

    # 3. Fail-closed mutation proofs (6 distinct regressions MUST fail!)
    mutations = []
    m1 = copy.deepcopy(good_desktop)
    m1["desktop_tools"].pop()
    mutations.append(("drop_tool_24", "macos", m1))

    m2 = copy.deepcopy(good_desktop)
    m2["cloud_wire_setup"]["gemini_live"]["route"] = {"provider": "GeminiLive"}
    mutations.append(("forbidden_route_key", "macos", m2))

    m3 = copy.deepcopy(good_desktop)
    m3["http_security"]["vectors"]["SEC-HTTP-05"]["cache_control"] = ""
    mutations.append(("missing_422_no_store", "macos", m3))

    m4 = copy.deepcopy(good_desktop)
    m4["barge_in_metrics"]["voice_barge_in_abort_ms"] = 13.63
    mutations.append(("slow_voice_barge_in", "macos", m4))

    m5 = copy.deepcopy(good_desktop)
    m5["barge_in_metrics"]["unsafe_misclicks"] = 1
    mutations.append(("unsafe_misclick", "macos", m5))

    m6 = copy.deepcopy(good_phone)
    m6["phone_error_codes"].remove("destructive_alert_blocked")
    mutations.append(("missing_phone_tcc_error", "iphone_duo", m6))

    for label, plat, mut in mutations:
        ok_m, _ = verify_report(spec, plat, mut)
        assert not ok_m, f"fail-closed mutation '{label}' unexpectedly passed!"

    total_vec = (
        len(spec["http_security_and_headers"]["csrf_and_header_vectors"])
        + len(ws_cases)
        + len(phone_url_cases)
        + len(phone_hw_cases)
        + len(spec["phone_duo_parity_vectors"]["tcc_system_alert_cases"])
        + len(picker_cases)
        + len(cred_cases)
        + len(pair_cases)
        + len(intent_cases)
    )
    print(
        f"CLIENT_PARITY_SELFTEST_PASS platforms=4 vectors={total_vec} "
        f"desktop_tools={mcp_count(spec)} fail_closed_mutations={len(mutations)}/{len(mutations)}"
    )
    return 0


def mcp_count(spec: Dict[str, Any]) -> int:
    return int(spec["mcp_surface"]["desktop_tool_count"])


def _http_probe(
    base_url: str, method: str, path: str, headers: Dict[str, str], body: str
) -> Tuple[int, str, str]:
    req = urllib.request.Request(
        base_url.rstrip("/") + path,
        data=body.encode("utf-8") if method == "POST" else None,
        headers=headers,
        method=method,
    )
    try:
        with urllib.request.urlopen(req, timeout=5) as resp:
            return (
                resp.status,
                resp.headers.get("Cache-Control", ""),
                resp.read().decode("utf-8", errors="replace"),
            )
    except urllib.error.HTTPError as err:
        return (
            err.code,
            err.headers.get("Cache-Control", ""),
            err.read().decode("utf-8", errors="replace"),
        )


def run_check_live_mac(spec_path: pathlib.Path, bin_path: str, base_url: str) -> int:
    """Safe read-only live check on Mac mini: --stdio tools/list + non-mutating Hub probes."""
    spec = json.loads(spec_path.read_text(encoding="utf-8"))
    failures: List[str] = []

    # 1. Live --stdio tools/list check (read-only)
    init_msg = json.dumps(
        {
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "client-parity-verifier", "version": "1"},
            },
        }
    )
    list_msg = json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}})
    proc = subprocess.run(
        [bin_path, "--stdio"],
        input=init_msg + "\n" + list_msg + "\n",
        text=True,
        capture_output=True,
        timeout=10,
        check=False,
    )
    tools: List[str] = []
    missing_ann = 0
    for line in proc.stdout.splitlines():
        try:
            obj = json.loads(line)
            if obj.get("id") == 2 and "result" in obj:
                tlist = obj["result"]["tools"]
                tools = [t["name"] for t in tlist]
                missing_ann = sum(1 for t in tlist if not t.get("annotations"))
        except json.JSONDecodeError:
            continue
    exp_tools = spec["mcp_surface"]["desktop_expected_tools"]
    if len(tools) != len(exp_tools) or set(tools) != set(exp_tools) or missing_ann != 0:
        failures.append(
            f"live stdio tools mismatch: got={len(tools)} missing_ann={missing_ann}"
        )

    # 2. Safe read-only + 403/422/400 non-mutating HTTP checks against Hub
    st_h, _, _ = _http_probe(base_url, "GET", "/health", {}, "")
    if st_h != 200:
        failures.append(f"GET /health={st_h} expected 200")
    st_hub, _, _ = _http_probe(base_url, "GET", "/hub/status", {}, "")
    if st_hub != 401:
        failures.append(f"GET /hub/status={st_hub} expected 401")

    for r in ("/ui/diagnostics", "/ui/spoke", "/ui/local-models"):
        st, cc, _ = _http_probe(base_url, "GET", r, {}, "")
        if st != 200 or "no-store" not in cc.lower():
            failures.append(f"GET {r} status={st} cache_control={cc!r}")

    for vec in spec["http_security_and_headers"]["csrf_and_header_vectors"]:
        st, cc, _ = _http_probe(
            base_url, vec["method"], vec["path"], vec["headers"], vec["body"]
        )
        if st != vec["expected_status"]:
            failures.append(f"{vec['id']} status={st} expected {vec['expected_status']}")
        if vec["require_cache_control"] not in cc.lower():
            failures.append(
                f"{vec['id']} Cache-Control={cc!r} missing {vec['require_cache_control']!r}"
            )

    if failures:
        print("LIVE_MAC_PARITY_FAIL:", json.dumps(failures), file=sys.stderr)
        return 1
    print(
        f"LIVE_MAC_PARITY_PASS tools={len(tools)}/{len(exp_tools)} missing_ann=0 "
        f"http_vectors={len(spec['http_security_and_headers']['csrf_and_header_vectors'])}/6 no_store=100%"
    )
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(
        description="CircuitPaw Pilot shared client-parity conformance verifier"
    )
    parser.add_argument("--spec", type=pathlib.Path, default=DEFAULT_SPEC)
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--check-live-mac", action="store_true")
    parser.add_argument(
        "--mac-bin", default=os.path.expanduser("~/.mac-mcp/bin/mac-mcp-rs")
    )
    parser.add_argument("--base-url", default="http://127.0.0.1:8000")
    parser.add_argument("--check-report", type=pathlib.Path, default=None)
    parser.add_argument(
        "--platform",
        choices=["macos", "windows", "linux", "iphone_duo"],
        default="macos",
    )
    args = parser.parse_args()

    if args.self_test:
        return run_self_test(args.spec)
    if args.check_live_mac:
        return run_check_live_mac(args.spec, args.mac_bin, args.base_url)
    if args.check_report is not None:
        spec = json.loads(args.spec.read_text(encoding="utf-8"))
        rep = json.loads(args.check_report.read_text(encoding="utf-8"))
        ok, failures = verify_report(spec, args.platform, rep)
        if not ok:
            print("REPORT_PARITY_FAIL:", json.dumps(failures), file=sys.stderr)
            return 1
        print(f"REPORT_PARITY_PASS platform={args.platform}")
        return 0

    parser.print_help()
    return 2


if __name__ == "__main__":
    sys.exit(main())
