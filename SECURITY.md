# Security Policy

## Supported Versions

Security updates are provided for the latest release of each Farsite CLI:

| Tool | Supported |
| :--- | :--- |
| `farsite-web` | Latest `0.9.x` release |
| `farsite-game` | Alpha (latest `main`) |

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for security vulnerabilities.

Instead, report vulnerabilities privately using **GitHub Private Vulnerability Reporting** on this repository (`Security` tab → `Report a vulnerability`), or contact the maintainers directly if private reporting is unavailable.

Please include:
- The affected binary (`farsite-web`, `farsite-game`, or a specific crate) and version (`--version`).
- Your OS and architecture (for example, macOS arm64, Linux x86_64, Windows x64).
- Minimal steps to reproduce or a proof of concept.
- Potential impact (for example, guardrail bypass, secret exposure, symlink traversal, or remote code execution).

We will acknowledge reports within 3 business days and coordinate disclosure once a fix is ready.

## Security Model

Farsite is designed to run locally for AI agents and developers:
- Daemon sockets and local proxy/SDK endpoints bind strictly to the local machine (`127.0.0.1` or owner-only Unix/Windows sockets).
- Session guardrails (`--allow-origin`, `--block-origin`, `--read-only-http`, `--confirm-writes`) can only become stricter within a session.
- Vault secrets are filled directly into target fields and automatically redacted from HAR exports and trace bundles.
- `farsite-game` is strictly zero-injection and connects only to local development, debug, or Play-In-Editor builds.
