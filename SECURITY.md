# Security Policy

Ricochet is a local desktop audio recorder. It has no accounts, no telemetry, no network code and no auto-updater. Recordings and drafts stay on the user's computer.

## Supported versions

| Version | Supported |
|---|---|
| 0.1.x | Yes |

## Reporting a vulnerability

Please **do not** open a public issue for a security problem. Use GitHub's private vulnerability reporting on the repository (Security → Report a vulnerability) or contact OMB.live through [https://omb.live](https://omb.live).

Include the affected version, operating system and audio backend, reproduction steps or a proof of concept, and the impact you believe it has. Avoid attaching private audio or personal data.

We aim to acknowledge reports within a few days and will coordinate disclosure with you.

## Areas of interest

- Draft files or temporary `.part` files being left with wider permissions than intended.
- Unsafe handling of filenames, folders or external commands (Ricochet opens folders with `xdg-open` without a shell and does not execute recording paths).
- Memory-safety issues in the small FFI bindings to libFLAC and LAME.
- A path where a recording could be overwritten or exposed without explicit user action.
- Denial of service from malformed audio-device data or very large takes.

## Not security issues

- Recordings that a user deliberately saves to a shared or world-readable folder (normal file permissions and umask apply to saved output; drafts in the state directory are owner-only).
- Audio picked up from speakers by a microphone during external playback.
- Third-party libraries' own advisories that do not affect how Ricochet uses them; still welcome as a report if unsure.
