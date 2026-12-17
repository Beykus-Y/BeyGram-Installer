# Offline update feed contract (MVP 5 subset)

`plume_feed` verifies metadata and package bytes. It does not retrieve a feed,
open or install a package, modify application identity, or contact Apple.

## Trust input

Configure one Ed25519 public key (32 raw bytes) and one allowed HTTPS origin
out of band for each of Release and DEV. Use different keys for each channel.
Never accept a key, channel selection, version floor, or trusted origin from
the feed. There are no production keys, URLs, or secrets in this crate.
No automatic trust on first use, key rotation, or signature-algorithm
negotiation is defined by this schema.

## Wire format: schema 1

Use one UTF-8 JSON object (max 16 KiB, no duplicate or unknown fields) and one
detached, raw 64-byte Ed25519 signature. Sign the ASCII bytes of
`BeyGram Installer feed`, a single zero byte, then the original JSON bytes.
Do not parse or reserialize before verifying the signature. The filename or
extension of either input is not trusted.

| Field | Meaning |
| --- | --- |
| `schema` | Numeric value `1`. |
| `channel` | Lowercase `release` or `dev`; must match the selected verifier. |
| `version` | Dotted numeric version with three or four components, range 0–4294967295 each, without leading zeros. Three components compare as if a zero fourth component were supplied. No prerelease suffix. |
| `build` | Positive integer, strictly increasing within that channel, including across marketing versions. |
| `url` | Absolute HTTPS package URL with exactly the configured origin (scheme, host and effective port), no user info or fragment. |
| `size` | Exact package length in bytes, positive and at most 2 GiB. |
| `sha256` | 64 hexadecimal digits of the package SHA-256. |
| `minimum_ios` | Array of three unsigned integers: major, minor, patch. |
| `published_at`, `expires_at` | UTC Unix seconds. Reception must be in `[published_at, expires_at)`; validity cannot exceed 30 days. |

Pass a reliable UTC time, the device OS version, and this channel's highest
applied version/build (including any installed version). A lower marketing
version or lower build is a downgrade. Matching the applied build is a no-op;
retrying a pending package is allowed before recording its build as applied.
Use no floor only on a verified fresh install. Future callers must persist the
floor independently for each channel across restarts. A lost or unknown floor
on an existing installation must not be silently treated as a fresh install.

The streaming check reads at most the signed size plus one byte, compares
the exact byte count and SHA-256, and returns success only for those bytes.
Callers must preserve the same verified bytes in private immutable staging from
verification through eventual use. Never re-open a public mutable path assuming
its earlier verification still applies. Before use, re-check policy for the
current clock/device/channel/floor. Any future downloader must independently
enforce the same HTTPS origin on network redirects and limit network reads
and disk use before allocation or download. This verifier grants no download
or installation approval.

## Verification and follow-up

```sh
cargo +1.100.0 test --locked -p plume_feed
```

Unit tests generate temporary Ed25519 test keys in memory and use synthetic
byte strings, not IPA files. They cover separate channel pins, signed-byte
integrity, strict format, URL origin, expiry, version/build rollback, OS version,
and byte length/digest. No test calls a network endpoint or needs an account.

Remaining in #6: approve the actual sources and deployment key/rotation policy,
persist the per-channel version floor, implement opt-in scheduling and downloader
staging/caching, handle prompts and installation separately, and do device and
interruption/recovery acceptance. This PR provides none of that behavior.
