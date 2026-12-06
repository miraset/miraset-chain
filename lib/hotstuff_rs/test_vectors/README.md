# ML-DSA-65 test vectors (MIRASET PATCH #25)

The ML-DSA-65 subset of two public vector suites, run by
`src/types/hybrid_signature_vector_tests.rs` against the `libcrux-ml-dsa` portable functions that
`src/types/hybrid_signature.rs` calls.

| File | Source | Pinned commit | SHA-256 of the upstream file | Cases |
|---|---|---|---|---|
| `mldsa65_acvp_keygen.txt` | [usnistgov/ACVP-Server](https://github.com/usnistgov/ACVP-Server) `gen-val/json-files/ML-DSA-keyGen-FIPS204/internalProjection.json` | `c719d09ba78c58c8a2083f0967c23fafb2e088bc` | `d4f2771fcb883f8cb77503b6e10416b0e2d4f7c20f5cd4998fa387a3b8ac9c8c` | 25 (seed → pk, SHA-256 of sk) |
| `mldsa65_acvp_sigver.txt` | ACVP-Server `gen-val/json-files/ML-DSA-sigVer-FIPS204/internalProjection.json`, external interface, pure | `c719d09ba78c58c8a2083f0967c23fafb2e088bc` | `4854f7925098fab1a5d934ad9d18c7173588257fded326749977630d5fe9173a` | 15 |
| `mldsa65_wycheproof_verify.txt` | [C2SP/wycheproof](https://github.com/C2SP/wycheproof) `testvectors_v1/mldsa_65_verify_test.json` | `20b256949ea8f21a11375619b1825027ca0668bd` | `1ca235f61928421a173a171780beb00264ae9155dc33c52a11e1766cc7979034` | 210 |
| `mldsa65_wycheproof_sign_seed.txt` | Wycheproof `testvectors_v1/mldsa_65_sign_seed_test.json` | `20b256949ea8f21a11375619b1825027ca0668bd` | `e26b2bb9ab8d45ed570ba6828c7e40b6fa3e1545bb8bc2c449c77531760133e0` | 88 |

Not covered:
- the 17 external-μ signing cases of `mldsa_65_sign_seed_test`, which the pure API cannot
  express;
- ACVP sigGen, HashML-DSA (pre-hash) and the internal interface. Miraset uses only pure
  ML-DSA-65 with a context string.

Licences: ACVP-Server data is a work of the US government (public domain in the US);
Wycheproof is Apache-2.0.

Regenerate after a deliberate update (new pinned commit and hashes in the script):

```
python3 -I extract_mldsa65.py <directory with the four upstream files> .
```

The upstream directory holds `mldsa_65_verify_test.json`, `mldsa_65_sign_seed_test.json`,
`ML-DSA-keyGen-FIPS204.json` and `ML-DSA-sigVer-FIPS204.json`. The last two are the ACVP
`internalProjection.json` files, renamed.
