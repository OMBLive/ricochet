## What changed and why

<!-- A short summary of the problem and the fix. Link related issues. -->

## How it was tested

<!-- Commands, platforms, audio hardware/backends and manual checklist items. -->

- [ ] `cargo fmt -- --check`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] `cargo test --all-targets`
- [ ] Manual checks in `docs/TESTING.md` for the area touched (if audio, DSP, playback, export or UI flow)

## Checklist

- [ ] Change is focused and keeps Ricochet lightweight (no telemetry, accounts, network calls or webview)
- [ ] New dependencies, if any, have compatible licences and are noted in `THIRD_PARTY_NOTICES.md` when required
- [ ] User-facing text is clear and does not advertise individual contributors (public credits name OMB.live only)
- [ ] I agree my contribution is licensed under the project's MIT License (inbound = outbound; no CLA)
