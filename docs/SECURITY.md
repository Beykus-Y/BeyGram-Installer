# Security review

Static review of v2.7.3. Severity P0 means a release-blocking trust failure, P1 a high-impact exposure or destructive operation, P2 a narrower hardening or reliability issue, and P3 a lower-priority verification gap. The review used no user credentials or device records.

| Priority | Finding and evidence | Acceptance condition for later work |
|---|---|---|
| P0 | Anisette HTTP certificate verification is explicitly disabled in `3rdparty/omnisette/src/remote_anisette_v3.rs::make_reqwest` and the local provider's Apple lookup in `adi_proxy.rs`. The remote path uses that client for service metadata and Apple provisioning HTTP. It also follows provisioning URLs supplied by the lookup. WebSocket transport is separate. | Verify server certificates for all HTTP paths and constrain trusted endpoints. Exercise rejection with synthetic TLS fixtures. |
| P1 | `crates/plume_store/src/gsa_account.rs::GsaAccount` stores email, first name, ADSID, Xcode GS token and team. `store.rs::AccountStore::{save,save_sync}` writes ordinary JSON. `apps/plumeimpactor/src/defaults.rs::get_data_path` uses APPDATA or XDG configuration. Upstream has no OS credential vault or explicit restrictive ACL in these writes. | Protect developer tokens in OS credential storage, migrate existing state and test logout/revocation and metadata permissions. |
| P1 | `crates/plume_core/src/utils/certificate.rs::CertificateIdentity::new_with_session` writes clear PKCS#8 PEM under `keys/<team_id>/key.pem`. `create_pkcs12` uses an empty export password. GUI `subscriptions.rs::export_certificate` stages a P12 in the data directory, and `Signer::modify_bundle` embeds credential material in certain third-party integration flows. | Protect keys at rest, require explicit export and ensure export/staging cleanup. Exclude third-party credential embedding from BeyGram defaults. |
| P1 | `CertificateIdentity::request_new_certificate` reacts to quota error 7460 by trying serials from the full team list. GUI and refresh pass `certificate_reset::confirm`. CLI `commands/sign.rs` passes no callback, so it can attempt revocation without user confirmation. A candidate can belong to another installation or workflow. | Prohibit revocation during automatic servicing and on quota exhaustion. Require explicit ownership checks and consent for a manual certificate replacement. |
| P1 | `3rdparty/omnisette/src/lib.rs::AnisetteHeaders::get_anisette_headers_provider` silently falls back from StoreServicesCore to a third-party v3 provider. `remote_anisette_v3.rs` exchanges client/provisioning data and provisioning intermediates over HTTP/WebSocket and persists provisioning state in `state.plist` under its configuration path. The Apple password path is GrandSlam in `crates/plume_core/src/auth/account/login.rs`. The remote provider still requires a documented trust decision and lifecycle. | Document which provider is active, disclose endpoint and data categories, and require an approved provider configuration before unattended operation. |
| P1 | Standard pairing material is managed via usbmuxd in `plume_utils/src/device.rs::Device::pair`. Its app-container integration exports a record, and `get_rsd_pairing_file` caches a remote-pairing plist with ordinary file writes. `install_pairing_record` attempts to enable wireless lockdown and ignores that setting's error. | Keep host pairing on the OS transport path, restrict files, verify wireless configuration and exclude pairing files from logs, diagnostics and uploads. |
| P2 | `StoreServicesCoreADIProxy::with_custom_provisioning_path` loads native code via `AndroidLibrary::load` from the configured data directory. Changing a library there can change what code the user-session process executes. The source has no integrity check at this load boundary. | Require a verified library from a trusted location or use an approved alternate Anisette provider. |
| P2 | The GUI login window keeps transient password `String` copies and clears the field on submit. The account schema has no password field. CLI `commands/account.rs` accepts `--password`, which can expose it to shell history or process inspection. | Prefer interactive masked entry, limit copies and lifetime, and verify synthetic secrets never reach persistent state. |
| P2 | `plume_core/src/developer/session.rs` logs QH/V1 request and response bodies at debug level, and `apps/plumesign/src/main.rs` defaults the CLI log filter to debug. Refresh messages include local file paths, UDIDs and potentially account email in errors. Request headers and payloads require separate review before diagnostics are exported. | Redact identifiers and sensitive payloads by default and test logging with synthetic fixtures. |
| P2 | The refresh worker inherits the GUI user's privileges. Autostart uses current-user settings on Windows. Shared mutable JSON, separate daemon instances and multi-profile partial writes create a risk of lost state or misleading success. | Use shared device locking, atomic persistence and verified profile readback. Keep background actions within the user session and authorize any future IPC explicitly. |
| P3 | GrandSlam and DeveloperSession use reqwest with HTTPS. The workspace enables system proxies and the Windows core manifest enables native TLS due to the upstream platform-verifier issue. Effective trust stores and proxy behavior have not been exercised on each OS. | Verify certificate rejection and proxy behavior with test endpoints and record the active TLS backend on each OS. |

See [Licensing](LICENSES.md) for redistribution findings and [Build](BUILD.md) for dependency verification.


## Dependency advisories

RustSec `cargo-audit 0.23.0` found 49 advisory matches and 36 warnings across the 938 locked packages using advisory database commit `10db6998b5d74ec438bcf0763125bd425a068a8f`. Warnings comprise 12 unmaintained, 18 unsound and 6 yanked entries. Counts are lockfile-level matches, so they include platform-specific and build-only dependencies. Triage applicable features and call sites before assigning production severity.

The P1 extraction finding concerns `Package::get_package_bundle`, which calls `zip 8.6.0`'s `ZipArchive::extract` on the caller-provided IPA. Review the extraction advisories and adopt a fixed version or a narrowly scoped mitigation before handling untrusted IPA or enabling automatic updates. Review network-facing TLS and HTTP dependencies next. The lockfile is preserved at the upstream baseline for this audit.

## MVP 0.1 storage and provider behavior

- CLI, GUI and the refresh daemon select local StoreServicesCore. Remote Anisette is an explicit library configuration. The selected service receives the provisioning identifier, Apple provisioning intermediates, the ADI blob and the client IP. The Apple ID password and developer token are sent only by the separate Apple authentication flows.
- Managed account JSON, PKCS#8 signing keys, remote pairing plists and provider-scoped remote ADI files use authenticated encryption with a per-record key in the user OS vault. Linux requires an unlocked Secret Service collection in the desktop session. A missing key, locked vault or unauthentic record fails closed. A valid legacy record is parsed before it is replaced atomically. If migration cannot complete, the legacy record stays available for retry. Keep the same data directory when upgrading because the vault identity is bound to the record's canonical location. Existing backups, filesystem snapshots and user-created exports require separate handling.
- The old unscoped remote `state.plist` has no trustworthy provider identity. Explicit remote provisioning creates new provider-scoped state. An old `state.plist` and older staged `*_certificate.p12` exports can be removed from the app data directory after checking that they are no longer needed.
- Standard host pairing remains with usbmuxd. Transferring a pairing record to a specific app is still available through an explicit device action. Automatic signing-key and pairing-record transfers to apps inferred from an IPA were removed. Explicit PKCS#12 exports use a generated password shown in the export UI.

The current lockfile dispositions and per-platform reachability are in [MVP 0.1 RustSec disposition](RUSTSEC_MVP01.md). IPA metadata is bounded at preflight and extraction takes place in a fresh private staging directory after path and file-type validation. IPC and native-device acceptance remain separate verification. A stale GUI or background account snapshot cannot recreate a removed credential after another process saved a newer revision.

## Refresh diagnostics

The GUI's scheduled refresh and the tray's “Refresh Now” failure reporting use
fixed operation-stage messages. They do not forward underlying errors, Apple
IDs, app/device names, package paths, device IDs, URLs, tokens, key text or
pairing data into refresh logs or desktop notifications. Certificate quota
error 7460 remains distinct and directs the user to the team owner. The shared
signer no longer logs bundle paths, and certificate parsing logs no PEM label.
The shared GUI/CLI logger filters the `apple_codesign` dependency target and
its submodules at every level because its stock INFO and WARN records print
local signing paths. First-party refresh stage and failure messages still log.

This is a local reporting boundary, not a global logger audit. It adds no log
file, export or upload, changes no install/refresh decisions, and does not
redact all logs from dependencies, other user-initiated features or OS services.
The regression tests use synthetic error data only; no Apple account or device
is needed. See #7 for the remaining diagnostic and packaging work.
