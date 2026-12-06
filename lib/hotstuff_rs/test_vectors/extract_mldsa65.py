#!/usr/bin/env python3
"""Extract the ML-DSA-65 subset of the upstream vector files into compact line files.

MIRASET PATCH #25. Usage (run with `python3 -I`, upstream files in their own directory):

    extract_mldsa65.py <upstream dir> <output dir>

The upstream directory holds (pinned commits and SHA-256 in README.md):
    mldsa_65_verify_test.json, mldsa_65_sign_seed_test.json            (C2SP/wycheproof)
    ML-DSA-keyGen-FIPS204.json, ML-DSA-sigVer-FIPS204.json             (usnistgov/ACVP-Server,
                                                                        internalProjection.json)
Output: one record per line, fields separated by one space, hex lowercase, "-" for empty.
"""
import hashlib
import json
import sys
from pathlib import Path

PINNED = {
    "mldsa_65_verify_test.json": "1ca235f61928421a173a171780beb00264ae9155dc33c52a11e1766cc7979034",
    "mldsa_65_sign_seed_test.json": "e26b2bb9ab8d45ed570ba6828c7e40b6fa3e1545bb8bc2c449c77531760133e0",
    "ML-DSA-keyGen-FIPS204.json": "d4f2771fcb883f8cb77503b6e10416b0e2d4f7c20f5cd4998fa387a3b8ac9c8c",
    "ML-DSA-sigVer-FIPS204.json": "4854f7925098fab1a5d934ad9d18c7173588257fded326749977630d5fe9173a",
}


def load(src: Path, name: str) -> dict:
    data = (src / name).read_bytes()
    digest = hashlib.sha256(data).hexdigest()
    if digest != PINNED[name]:
        sys.exit(f"{name}: sha256 {digest} is not the pinned {PINNED[name]}")
    return json.loads(data)


def h(value) -> str:
    value = (value or "").lower()
    return value if value else "-"


def write(out: Path, name: str, header: str, lines: list[str]) -> None:
    (out / name).write_text(header + "\n" + "\n".join(lines) + "\n")
    print(f"{name}: {len(lines)} lines")


def main() -> None:
    src, out = Path(sys.argv[1]), Path(sys.argv[2])

    keygen = load(src, "ML-DSA-keyGen-FIPS204.json")
    lines = []
    for group in keygen["testGroups"]:
        if group["parameterSet"] != "ML-DSA-65":
            continue
        for t in group["tests"]:
            sk_hash = hashlib.sha256(bytes.fromhex(t["sk"])).hexdigest()
            lines.append(f'{h(t["seed"])} {h(t["pk"])} {sk_hash}')
    write(out, "mldsa65_acvp_keygen.txt",
          "# ACVP ML-DSA-keyGen-FIPS204, ML-DSA-65: seed pk sha256(sk)", lines)

    sigver = load(src, "ML-DSA-sigVer-FIPS204.json")
    lines = []
    for group in sigver["testGroups"]:
        if (group["parameterSet"], group["signatureInterface"], group["preHash"]) != (
            "ML-DSA-65", "external", "pure"):
            continue
        for t in group["tests"]:
            passed = "1" if t["testPassed"] else "0"
            lines.append(f'{passed} {h(t["pk"])} {h(t["message"])} {h(t["context"])} '
                         f'{h(t["signature"])}')
    write(out, "mldsa65_acvp_sigver.txt",
          "# ACVP ML-DSA-sigVer-FIPS204, ML-DSA-65 external pure: passed pk msg ctx sig", lines)

    verify = load(src, "mldsa_65_verify_test.json")
    lines = []
    for group in verify["testGroups"]:
        lines.append(f'key {h(group["publicKey"])}')
        for t in group["tests"]:
            lines.append(f'tc {t["tcId"]} {t["result"]} {h(t["msg"])} {h(t.get("ctx"))} '
                         f'{h(t["sig"])}')
    write(out, "mldsa65_wycheproof_verify.txt",
          "# Wycheproof mldsa_65_verify_test: key pk | tc id result msg ctx sig", lines)

    sign = load(src, "mldsa_65_sign_seed_test.json")
    lines = []
    skipped = 0
    for group in sign["testGroups"]:
        lines.append(f'key {h(group["privateSeed"])} {h(group["publicKey"])}')
        for t in group["tests"]:
            if "msg" not in t:
                # External-mu ("Internal") cases: the pure API cannot express them.
                skipped += 1
                continue
            lines.append(f'tc {t["tcId"]} {t["result"]} {h(t["msg"])} {h(t.get("ctx"))} '
                         f'{h(t.get("rnd"))} {h(t.get("sig"))}')
    write(out, "mldsa65_wycheproof_sign_seed.txt",
          "# Wycheproof mldsa_65_sign_seed_test: key seed pk | tc id result msg ctx rnd sig",
          lines)
    print(f"mldsa65_wycheproof_sign_seed.txt: skipped {skipped} external-mu cases")


if __name__ == "__main__":
    main()
