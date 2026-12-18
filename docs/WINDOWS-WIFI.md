# Windows Wi-Fi recovery (#4)

Connect a data-capable USB cable. Unlock the phone and confirm Apple's trust prompt **on the phone** if requested. In Apple Devices on Windows, select the device, choose General, enable “Show this [device] when on Wi-Fi”, and Apply. Use the same private local network on the PC and phone, then disconnect USB. [Apple Devices guide](https://support.apple.com/en-il/guide/devices-windows/mchl388b22c3/windows).

BeyGram Installer asks the local Apple device service for its inventory. A Wi-Fi entry does **not** by itself prove that the phone is reachable, paired for app installation, or able to renew a signing profile. With the phone selected and USB unplugged, choose **Check Wi-Fi**. A bounded, read-only request must receive the selected identity through that network handle. Positive feedback records a point-in-time reply, not signing, installation, or security attestation. If the check fails, restore USB, confirm the phone appears in Apple Devices, and check same-network isolation/firewall policy; do not expose ports or disable the firewall.

## Behavior

- Initial Trust in Windows Utilities is available only for a USB target. Merely seeing a Wi-Fi handle never initiates pairing.
- This recovery path runs only on Windows and uses the existing local mux. No LAN scanning, inbound socket, raw-IP pairing, copying pairing records, daemon installation, service configuration, or credential entry.
- At most 64 inventory records, a 16 KiB property response limit before allocation, and no broad property dump. One local inventory read every 5 seconds in normal operation; bounded retry delays of 1, 2, 4, 8, 16, then 30 seconds on service failures. Failed inventory invalidates stale routes. The watch restarts from current inventory after a sleep/service restart, even if the original disconnect event was lost.
- Route the existing refresh map by exact OS-reported device identity; prefer USB when both transports are present. The GUI retains its selected endpoint when available, otherwise switches only to the same device. The remembered choice lives only in this process. Multiple phones at cold start require explicit selection.
- An address or handle change creates a new route. A different phone reusing an existing handle, name or address does not inherit the previous selection. A late check cannot update a replacement selection. No device ID, address, name or pairing material is written by the recovery code to logs or files.
- Windows device operations use the same fixed local Apple mux as discovery. Trust verifies the reported identity on the same connection before Apple's existing handshake. Device installation revalidates the target after potentially lengthy preparation. A changed route or selection retires pending UI authority. Signing in returns to the package screen; choose Install again to confirm the visible target. Utilities results belong only to the screen instance that requested them.
- Other platforms retain the pre-existing listener; this is not a new wireless feature for Linux/macOS.

## Evidence and limits

An in-memory duplex test exercises the bounded Lockdown GetValue wire exchange used by the picker and reachability check (no pairing, session start or credentials). Additional tests use synthetic inventory/identity responses: dual-transport handover, multiple phones, service loss and reappearance at a new address, stale/mismatched responses, ambiguous routes and retry bounds. CI also compiles both binaries, tests the workspace, runs Clippy and checks formatting. The Windows job packages its exact unsigned x64 QA binaries after tests, checks PE machine type, launches the CLI help, and records the checkout/tree plus hashes. It does not publish a release or launch the GUI/daemon with a real device.

Physical Windows 10/11 + iPhone acceptance remains open: trust prompts and first USB pairing; actual alternative routes when locked, asleep or after either endpoint restarts; verified wireless install/renewal, app data and signing continuity. #5 (background renewal and its acceptance gates) is distinct. This change does not enable autostart, modify schedules, sign an IPA or close either issue.
