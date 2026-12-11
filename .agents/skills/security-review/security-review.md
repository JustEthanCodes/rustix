---
name: security-diff-review
description: Review code diffs and changes for introduced or exposed security vulnerabilities with plausible exploit paths, including auth/authz flaws, injection, unsafe deserialization, secret exposure, insecure defaults, and untrusted input handling. Outputs a boolean signal (`true`/`false`) alongside concrete vulnerability findings.
---

# Security Diff Review

Review the code change for security vulnerabilities it introduces or exposes. Focus strictly on exploitable flaws reachable through the changed code.

## Vulnerability Scope

Inspect the change for the following vulnerability classes:

- **Authentication & Authorization:** Missing or bypassable authn/authz checks, privilege escalation (vertical or horizontal), and cross-tenant data access (IDOR / tenant isolation failures).
- **Injection:** SQL injection, shell/command injection, path traversal, server-side template injection (SSTI), or unsafe query/expression construction.
- **Unsafe Deserialization:** Deserializing untrusted payloads using unsafe loaders or gadgets.
- **Sensitive Data & Secrets Exposure:** Hardcoded secrets or credentials in source code, leaking tokens/PII/secrets into logs or error responses, or returning restricted fields to unauthorized callers.
- **Insecure Defaults & Trust Boundaries:** Weak default configurations (e.g., permissive CORS, disabled TLS verification, open permissions) and missing validation or sanitization of untrusted input at a trust boundary.

## Review Methodology

1. **Identify Entry Points & Trust Boundaries:** Locate every point in the diff where external, user-controlled, or cross-tenant data enters or crosses a trust boundary.
2. **Taint-Trace End-to-End:** Trace each untrusted input from its entry point through intermediate transformations, storage, and authorization checks to its final sink or output.
3. **Verify Exploitability:** Confirm a plausible exploit path exists through the changed code. Check surrounding callers, middleware, and framework guarantees before concluding a check is missing.

## Exclusions (Do NOT Report)

- General code quality, formatting, or style issues.
- Missing unit or integration tests.
- Defense-in-depth or hardening suggestions that lack a concrete vulnerability and plausible exploit path.
- Pre-existing vulnerabilities unaffected by the change.

## Output Format

Structure your review strictly as follows:

1. **Signal:** Output `true` if you report at least one valid vulnerability; output `false` if you report none.
2. **Findings:** For each reported vulnerability, provide:
   - **Vulnerability Class & Location:** The issue type and the exact file(s) and code path(s) involved.
   - **Exploit Path (Source to Sink):** How untrusted input or an unauthorized caller reaches the vulnerable sink through the changed code.
   - **Impact:** The concrete security consequence (e.g., cross-tenant data read, arbitrary command execution, privilege escalation).