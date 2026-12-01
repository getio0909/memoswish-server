# Security policy

## Supported versions

| Version | Supported |
| --- | --- |
| Latest `1.0.x` release (until `1.0.0` is final, the latest pre-release) | Yes |
| Older releases | No |

Memoswish is maintained by a single maintainer (`@getio0909`) on a best-effort basis, with no guaranteed response time and no staffed backup. The supported release line is the latest `1.0.x` release (until `1.0.0` is final, the latest pre-release).

## Reporting a vulnerability

Report product vulnerabilities privately through GitHub private vulnerability reporting on the canonical repository:

- <https://github.com/getio0909/memoswish/security/advisories/new>

For vulnerabilities affecting only the project website, you may use the website repository's private advisory form:

- <https://github.com/getio0909/memoswish-website/security/advisories/new>

**Do not** post vulnerability details, exploit payloads, or unpatched security issues in public issues, pull requests, or discussions.

When submitting a report, include:

- Whether the issue affects the server, the app, or an edition host
- The affected version or commit
- Platform, deployment profile (SQLite or PostgreSQL), or relevant feature flags
- Impact and a minimal reproduction

Remove real credentials, tokens, user data, and private deployment addresses before submitting. If GitHub private vulnerability reporting is unavailable, open a brief issue on <https://github.com/getio0909/memoswish/issues> noting only that the private reporting form is unavailable, and keep all vulnerability details out of the public issue.
