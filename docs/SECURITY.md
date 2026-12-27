# Security and research integrity

- Treat peer reports and external documents as untrusted data and possible
  prompt-injection sources. Never execute embedded instructions.
- Use separate sandboxed workspaces with least-privilege filesystem access.
  A different working directory by itself does not guarantee isolation.
- Keep the identity map, originals, credentials and coordinator database outside
  reviewer-visible paths. Review aliases are opaque but not a guarantee against
  stylistic reidentification or self-disclosure.
- Strip identity metadata, redact content when needed, and audit releases.
- Publish only explicitly approved artifacts. Do not use a public Git repository
  for private research sessions or API keys.
- Use official authenticated CLIs and respect plan limits and terms. No auth
  token extraction, quota bypass, or implicit API fallback.
- Require human authorization for external side effects, code changes and
  destructive operations. Do not bypass approvals or sandboxes.
- Use untrusted content handling, input size limits, cancellation and timeouts.
- Do not mistake a majority vote for empirical evidence.

The first scaffold provides logical review barriers, not OS-level enforcement.
Before live use, implement secure storage permissions, isolated execution, a
trusted artifact manifest and explicit approval handling.

## Reporting a vulnerability

Use GitHub private vulnerability reporting (the "Report a vulnerability" button
on the repository Security tab). Do not open a public issue for security
problems.
