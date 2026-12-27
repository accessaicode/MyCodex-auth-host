# MyCodex authentication core release

These archives contain the Codex-only `mycodex-auth-host` entry point, its
identity manifest, upstream MIT license and a build-time dependency report.
They contain no accounts, tokens, databases or `.codex` configuration.

## Platforms

| Artifact target | Build baseline | Runtime requirements |
| --- | --- | --- |
| `x86_64-pc-windows-msvc` | Windows Server 2022 runner | Windows x64; validate the intended Windows version before distribution |
| `x86_64-unknown-linux-gnu` | Ubuntu 22.04 x64 | Compatible glibc and the shared libraries listed in `dependencies.txt` |
| `aarch64-unknown-linux-gnu` | Ubuntu 22.04 ARM64 | Compatible glibc and the shared libraries listed in `dependencies.txt` |
| `aarch64-apple-darwin` | macOS 15 Apple Silicon | Built with macOS 12 deployment target; CI execution covers macOS 15 only |

Intel Macs and Windows ARM64 are not built by this workflow.

The Linux entry point runs without opening a desktop window, but the current
upstream library still links GTK/WebKitGTK. It is **not a standalone static
binary** and is not intended for Alpine/musl. On Ubuntu 22.04 the corresponding
runtime packages include `libwebkit2gtk-4.1-0`, `libgtk-3-0`,
`libayatana-appindicator3-1` and `libssl3`. The attached `ldd` and symbol-version
report is authoritative for each build; another distribution needs matching
libraries. Deployment must detect these requirements before replacing a host.
The workflow installs build dependencies on its runner, not on user targets.

macOS binaries are not Developer ID signed or notarized by this workflow.
Native CI tests do not establish Gatekeeper acceptance or test every supported
OS version. Packaging, remote installation and OS compatibility acceptance
remain separate steps.

## Automatic capture diagnostics

Each target's private authentication data directory contains `auto-capture.jsonl`.
On local Windows this is under `%LOCALAPPDATA%\MyCodex\auth-core\<target-hash>`;
WSL and SSH hosts use their own configured `--data-dir`. The file rolls over at
1 MiB to `auto-capture.previous.jsonl`, retaining one archive across restarts.

Each completed capture attempt records its UTC time, process/source revision,
read/write trigger, identity kind, provider/candidate/exact-match counts, selection
branch, final state or error code, and the last stage reached. Mutation flags
indicate whether account import, provider persistence and current-provider
selection completed before a failure. `new_identity` means no existing provider
matched; `identity_fallback` means several known variants required a stable choice.
Other branches describe exact, previous-provider and single-identity matches.

Provider and account references are SHA-256 hashes of internal record IDs for
correlation. Logs exclude names, emails, identity claims, credentials, URLs and
configuration contents. Logging is best effort: failure to write a log does not
change authentication behavior. When investigating another unexpected capture,
preserve both log files promptly; old records are bounded by rotation. These logs
cannot reconstruct captures that occurred before this diagnostic feature existed.

## Build and publication

`.github/workflows/auth-core-release.yml` runs only on manual dispatch. A branch
run produces test artifacts; an `auth-core-v<hostVersion>` tag run publishes a
Release after all four platforms pass the native core/GUI process tests and
package verification. Neither branch changes nor tag pushes start this workflow.

See `docs/mycodex-auth-release.md` in the MyCodex Auth Host repository for
build instructions and release verification.

The release contains four native archives, four target metadata files,
`release-manifest.json` and `SHA256SUMS.txt`. Each archive includes this document
as `RUNTIME.md`; keep it alongside the upstream `LICENSE` and dependency report.
Published assets must not be replaced under an existing version.

The embedded upstream/source revisions identify the code used. Checksums detect
changed files, but a checksum downloaded alongside a file is not an independent
trust root; clients pin the expected release identity and hashes.

Cloud build success means the binaries passed tests on their runners. It does
not mean any user machine was deployed or modified. Release signing and target
OS acceptance remain separate from these checks.
