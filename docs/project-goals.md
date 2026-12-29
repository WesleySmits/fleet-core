# Project goals

What must become true for the person using Fleet Core in its current phase (towards `v0.5.0` daily use), and how we will see it.

## Main goal: Reliable sole foundation across all of Wesley's computers

- **Outcome:** Wesley runs Fleet Core (`v0.5.0`) daily as the single, trusted foundation on his Macs and Ubuntu machine for skills, general instructions, continuous 24-hour resource history, and safe cleanup, without falling back to the legacy Fleet scripts or manually piecing together what happened after a failed or interrupted action.
- **Measurement:**
  - **command:** `fleet version`, `fleet monitor`, and `fleet status --all` on each paired machine confirm `v0.5.0` is installed and collecting history.
  - **observation:** Count how many times over 7 consecutive days of normal work Wesley has to fall back to the legacy Fleet scripts or inspect state files by hand after an error.
  - **Wesley's judgment:** At the end of the 7 days, Wesley confirms he trusts Fleet Core enough to retire the legacy scripts for daily use.
- **Current value (2026-12-29):** `v0.4.0` is the latest published release (`gh release list`). Most `v0.5.0` work is on `main`, with PR #97 (`fleet operations`) still open. Skills and instructions sync is active on iMac (paired with MacBook), `~/.local/bin/fleet` is not installed from a release yet, and `fleet monitor` is not enabled yet. 7-day fallback count and daily-use judgment: `unknown`.
- **Target:** `v0.5.0` installed and active with `fleet monitor` on Wesley's main computers; `0` fallbacks to legacy Fleet scripts or manual state-file inspection over 7 consecutive days; Wesley confirms readiness to move on.
- **What may not get worse:** Existing safety guarantees (fresh confirmation for irreversible actions, no silent data loss, no background daemon), performance and memory limits in `docs/limits.md`, and Ubuntu 26.04 + macOS verification.
- **What changes if we hit or miss it:**
  - **If hit:** Close out the daily-driver phase, retire overlapping legacy Fleet scripts, and shift the next phase to onboarding external users cleanly.
  - **If miss:** Freeze new feature work and fix the exact friction points, missing explanations, or recovery gaps that caused the fallback before expanding scope.

## Subsystem goal: Trustworthy worktree merge status without manual `git fetch`

- **Outcome:** When Wesley explicitly refreshes worktrees, Fleet Core reliably tells him whether a worktree's work is already on remote `main` without requiring him to run `git fetch` in every project first, so finished worktrees can actually be cleaned up.
- **Measurement:**
  - **command:** Automated tests covering on-demand remote merge checks (merged commit, squash merge, unmerged work, offline/unreachable remote returning `unknown`, and confirming no repository hooks run and the local checkout is untouched).
  - **observation:** During a real worktree cleanup pass across Wesley's projects, count how many actually merged worktrees still show as blocked only because local `origin/main` was stale.
  - **Wesley's judgment:** Cleaning up old worktrees feels straightforward instead of hitting false "not merged" blocks.
- **Current value (2026-12-29):** Not implemented (`docs/worktrees.md` checks local fetched `refs/remotes/origin/HEAD` only). Real-world false-block count: `unknown`.
- **Target:** `0` false "not merged" blocks caused by stale local refs when online during an explicit worktree refresh, and clean `unknown` reporting when offline, with zero local repo mutations.
- **What may not get worse:** Offline safety (never failing a scan silently or guessing "merged" when offline), zero background network activity, and zero execution of repository Git hooks or filters.
- **What changes if we hit or miss it:**
  - **If hit:** Keep the on-demand remote check as the standard way Fleet verifies worktrees and use it from Fleet Desktop without extra workarounds.
  - **If miss:** Investigate why merges are still missed (for example authentication, remote layout, or squash detection) and either refine the check or keep merge verification explicitly manual.
