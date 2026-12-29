# Design principles

The choices between two defensible options that Fleet Core makes the same way every time.

1. **Choose a command that runs and exits over a background service or open port when adding monitoring, remote access, or automation.**
   - *Source:* `README.md`, `docs/worker.md`, `docs/monitor.md` (PR #92), confirmed by Wesley.
   - *Example:* To record history while no app is open, `fleet monitor start` asks macOS or Linux to run `fleet monitor once` every minute and exit, instead of keeping a Fleet background service running.
   - *When this would be wrong:* If Fleet ever needs sub-second live updates, push alerts, or continuous cross-machine coordination where starting a command on demand is too slow.

2. **Choose saying "unknown" or refusing over guessing, auto-repairing, or showing zero when information is missing, unclear, damaged, or not owned by Fleet.**
   - *Source:* `docs/readers.md`, `docs/recovery.md`, `docs/share.md`, `docs/worktrees.md`, confirmed by Wesley.
   - *Example:* If two AI tools have different files for the same skill, `fleet share` leaves both alone instead of picking the newer one. If a metric or merge status cannot be checked, Fleet reports it as unknown rather than showing `0` or "clean".
   - *When this would be wrong:* For harmless presentation defaults (such as default display order) where stopping on minor ambiguity creates pointless friction and a wrong guess is cheap and obvious.

3. **Choose a fresh yes to the exact list over `--force` or bulk shortcuts when a change cannot be undone or comes through an agent.**
   - *Source:* `docs/operations.md`, `docs/configuration.md`, `docs/sync.md`, `docs/disk.md` (PRs #60, #83, #87), confirmed by Wesley.
   - *Example:* Removing worktrees or cleaning build folders requires confirming the exact list shown (or passing its matching approval code through an agent) and stops if anything changed before it runs. Fleet also never reads `fleet.toml` from the current folder.
   - *When this would be wrong:* For easily reversible actions that the user already named explicitly (such as `fleet rollback` or backing up worktree changes), or for deliberate unattended server automation without a person in the loop.

4. **Choose explicit verdicts in Fleet Core's JSON over letting apps or agents guess from error codes or human text when they must decide what to show or retry.**
   - *Source:* Wesley (on `fleet-app` PR #28), `docs/contracts.md`, `docs/client.md` (PRs #84, #95, #96).
   - *Example:* Failed commands include whether anything already changed and whether repeating the command is safe, instead of forcing the desktop app to guess from an error code like `busy`.
   - *When this would be wrong:* For purely visual choices that belong to one interface (such as color thresholds or column layouts), which would tie Core's contract to one app.

5. **Choose checking the real result and asking to settle unfinished work over silent retries or best-effort writes when changing a computer.**
   - *Source:* `docs/storage.md`, `docs/operations.md`, `docs/recovery.md` (PRs #4, #8, #11, #97), confirmed by Wesley.
   - *Example:* If an SSH connection drops after a change was approved, Fleet reports the outcome as unknown and asks for `fleet reconcile` to check what actually happened instead of trying the change a second time on its own.
   - *When this would be wrong:* For disposable scans that can be recomputed from scratch (such as a damaged disk or project scan), where replacing the old result on the next refresh is simpler and safe.

6. **Choose offline local checks without running repository code over background network sync or repo hooks when inspecting projects and worktrees, checking the remote only on an explicit refresh when fresh merge truth is needed.**
   - *Source:* Wesley (December 2026), `docs/readers.md`, `docs/projects.md`, `docs/worktrees.md`.
   - *Example:* Fleet never runs Git hooks or filters from a repository and never fetches in the background. When you explicitly ask to check whether a worktree is merged on `main`, checking the remote on demand (without changing your local checkout) is allowed, and if offline it reports the merge status as unknown.
   - *When this would be wrong:* For commands whose whole purpose is online work, such as connecting to another paired computer or updating tools with Homebrew.

7. **Choose refusing unsupported systems over weaker fallbacks when safe cleanup depends on the operating system or disk.**
   - *Source:* `README.md`, `docs/disk.md`, `docs/verify.md` (PRs #77 to #80, #91), confirmed by Wesley.
   - *Example:* Removing worktrees and cleaning build folders only runs on tested Apple Silicon macOS (APFS) and Ubuntu (ext4) disks; other filesystems or systems are refused honestly rather than falling back to generic deletion without safety checks.
   - *When this would be wrong:* If Fleet's primary users need broad support across mixed Linux filesystems or Windows where refusing blocks their main workflow.
