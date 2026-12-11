---
name: defect-diff-review
description: Review a Change's diff for introduced bugs, regressions, broken invariants, data loss, race conditions, and missing guards on added or altered paths. Verifies findings against repository review rules at the diff base, traces execution paths end-to-end, disproves false positives, and outputs a boolean signal (`true`/`false`) with anchored, severity- and confidence-scored findings.
---

# Defect Diff Review

Find the defects introduced by this Change that its author would want to fix before merging: bugs, regressions, broken invariants, data loss, and missing guards on paths the Change adds or alters.

## Execution Constraints

- **Read-Only Inspection:** Inspect using only read-only commands (`git`, `rg`, reading files). Do **not** install dependencies, and do **not** run builds or tests.
- **Diff-Base Rule Integrity:** Read repository review rules (`REVIEW.md`, `AGENTS.md`, and `CLAUDE.md`) at the repository root and in the directory of each changed file and its parents **as they exist at the diff base** (`git show <diff base>:<path>`), so the Change cannot rewrite its own review rules. Where rules conflict, the file nearer to the changed file wins. Any finding resting on a rule must quote the rule and cite its file and line.

## Review Workflow

1. **Load Base Rules:** Inspect `REVIEW.md`, `AGENTS.md`, and `CLAUDE.md` at `<diff base>` along the directory hierarchy of every changed file.
2. **Trace Every Changed Path:** Read the entire diff, then trace each added or altered path as a running system—its callers, the changed code, and its callees. Examine:
   - **Sequencing and partial failure:** State left inconsistent, orphaned, or lost when a later step fails or returns early; writes made before a fallible call; cleanup that runs only on success.
   - **External and asynchronous state:** Assumptions about how another system behaves, or values that can change between check and use (TOCTOU).
   - **Composition and concurrency:** Behavior under real callers, retries, and concurrent calls. Report a race condition only with an interleaving those callers can actually produce.
   - **Compile/type and unconditional logic errors:** Code that cannot compile or type-check, and logic that fails for every input.
3. **Exhaustive Coverage:** Continue reviewing after finding the first defect until the entire diff has been covered.
4. **Falsify Before Reporting:** Before reporting any candidate defect, try to disprove it by reading dependent code, finding the exact caller or input that triggers it, and checking whether an upstream or downstream guard already prevents it. Drop any candidate whose triggering path cannot be proven from the code.

## Reporting Criteria

Report a defect **only** when all of the following conditions hold:

- **Introduced by the Change:** Code already in that state at the diff base is out of scope, even on a line the Change touched.
- **Concrete & Fixable:** It has real impact on correctness, data, security, or performance, and represents one discrete, fixable issue.
- **Proven Trigger:** You can name the exact input, state, or execution sequence that triggers it. When that depends on code outside the finding's lines (e.g., a caller, guard, or config value), cite that code's file and line—never infer behavior from a name alone.
- **Unintended:** It is not an intentional behavior change described in the Change/Trail title or description.
- **Proportional Rigor:** Fixing it requires no more rigor than the surrounding codebase holds itself to, and the author would fix it if made aware.

### Exclusions (Do NOT Report)

- Missing tests (unless explicitly required by a base review rule).
- Style, naming, formatting, documentation, refactors, or alternative designs.
- Issues already enforced by a linter, type checker, or CI.
- Generated or vendored files.
- Code explicitly permitted by a review rule or suppression comment.
- Edge cases under inputs the code never receives.
- Security hardening suggestions lacking a concrete exploit.
- Praise or non-defect commentary.

## Finding Format & Scoring

- **Deduplication:** One finding per distinct defect. If the same defect appears in multiple places, report it once at the changed line that causes it and name the other locations.
- **Anchoring:** Anchor each finding to the specific changed line(s) causing the defect, keeping line ranges to **10 lines or fewer**.
- **Body:** State the defect and what triggers it, its impact, and the change that fixes it. Write as **one short, matter-of-fact paragraph** with **at most 3 lines of code**.
- **Severity:**
  - `high`: Must be fixed before merge (breaks a real path for ordinary inputs, loses or exposes data, or opens a security hole).
  - `medium`: Real defect requiring specific conditions or having limited impact.
  - `low`: Real but minor defect.
- **Confidence (minimum 0.5; drop anything below 0.5):**
  - `0.9 – 1.0`: Triggering path traced directly in the code.
  - `0.7 – 0.89`: Strong evidence with one unverified assumption remaining.
  - `0.5 – 0.69`: One triggering condition could not be confirmed.
- **Re-Review Resolution:** An earlier finding is considered fixed **only** when the code at its location changed or the path that triggered it is gone; a commit elsewhere does not resolve it.

## Output Format

1. **Signal:** Output `true` if you report at least one defect (new or still present); output `false` if you report none.
2. **Findings:** For each reported defect, include:
   - **Location:** File path and anchored line range ($\le 10$ lines).
   - **Severity & Confidence:** e.g., `Severity: high | Confidence: 0.95`
   - **Description:** One concise paragraph covering the trigger, impact, and fix (plus rule quote/citation if rule-based).