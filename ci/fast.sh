#!/bin/sh
# Fast daily test run during development. Runs every non-crash test once;
# keeps real flushes and 1-second CPU sampling on storage and status tests,
# while skipping physical F_FULLFSYNC barriers on the remaining macOS tests.
#
# Pass `--changed [base]` to run only the test binaries affected by files
# changed since `base` (defaults to `origin/main`, plus uncommitted edits).
# Any change to shared core files falls back to the full fast run.
# Run ci/macos.sh before merging to main.
set -eu
cd "$(dirname "$0")/.."
export RUSTFLAGS="${RUSTFLAGS:--D warnings}"

changed_only=0
base_ref=""
if [ "${1:-}" = "--changed" ]; then
    changed_only=1
    base_ref="${2:-}"
elif [ "$#" -gt 0 ]; then
    echo "usage: $0 [--changed [base-ref]]" >&2
    exit 2
fi

run_filter() {
    filter=$1
    if command -v cargo-nextest >/dev/null 2>&1; then
        if [ "$(uname)" = Darwin ]; then
            storage_expr="($filter) and (binary(store) or binary(journal) or binary(packages) or binary(status))"
            rest_expr="($filter) and not binary(store) and not binary(journal) and not binary(packages) and not binary(status)"
            # Run storage/status tests with real F_FULLFSYNC and 1s CPU sampling if selected.
            if cargo nextest list --locked --features crash-test -E "$storage_expr" 2>/dev/null | grep -q '^[a-zA-Z0-9_:-]'; then
                cargo nextest run --locked --features crash-test -E "$storage_expr"
            fi
            if cargo nextest list --locked --features crash-test -E "$rest_expr" 2>/dev/null | grep -q '^[a-zA-Z0-9_:-]'; then
                FLEET_NO_FLUSH=1 FLEET_FAST_MEASURE=1 cargo nextest run --locked --features crash-test -E "$rest_expr"
            fi
        else
            FLEET_NO_FLUSH=1 FLEET_FAST_MEASURE=1 cargo nextest run --locked --features crash-test -E "$filter"
        fi
    else
        cargo test --locked
    fi
}

if [ "$changed_only" -eq 0 ]; then
    run_filter 'not test(/crash_test/)'
    exit 0
fi

if [ -z "$base_ref" ]; then
    if git rev-parse --verify --quiet origin/main >/dev/null 2>&1; then
        base_ref="origin/main"
    elif git rev-parse --verify --quiet main >/dev/null 2>&1; then
        base_ref="main"
    else
        base_ref="HEAD"
    fi
fi

changed_files=$(
    {
        git diff --name-only "$base_ref...HEAD" 2>/dev/null || true
        git diff --name-only 2>/dev/null || true
        git diff --name-only --cached 2>/dev/null || true
        git ls-files --others --exclude-standard 2>/dev/null || true
    } | sed '/^$/d' | sort -u
)

if [ -z "$changed_files" ]; then
    echo "ci/fast.sh --changed: no changed files relative to $base_ref; nothing to run."
    exit 0
fi

bins=""
add_bins() {
    for b in "$@"; do
        case " $bins " in
            *" $b "*) ;;
            *) bins="$bins $b" ;;
        esac
    done
}

full_fallback=0
old_ifs=$IFS
IFS='
'
for path in $changed_files; do
    case "$path" in
        *.md|docs/*|LICENSE*|.gitignore)
            ;;
        tests/*.rs)
            name=${path#tests/}
            name=${name%.rs}
            add_bins "$name"
            ;;
        tests/sync/*)
            add_bins sync
            ;;
        tests/client/*)
            add_bins remote sync worker attention
            ;;
        benches/limits.rs)
            add_bins limits
            ;;
        src/worktrees|src/worktrees.rs|src/worktrees/*)
            add_bins fleet worktrees save remove unsaved
            ;;
        src/share|src/share.rs|src/share/*)
            add_bins fleet share
            ;;
        src/disk|src/disk.rs|src/disk/*)
            add_bins fleet disk clean snapshots tools services projects
            ;;
        src/projects|src/projects.rs|src/projects/*)
            add_bins fleet projects disk preferences attention
            ;;
        src/services|src/services.rs|src/services/*|src/docker.rs|src/plist.rs)
            add_bins fleet services disk attention
            ;;
        src/snapshots|src/snapshots.rs|src/snapshots/*)
            add_bins fleet snapshots disk
            ;;
        src/tools|src/tools.rs|src/tools/*|src/tool.rs)
            add_bins fleet tools disk
            ;;
        src/processes|src/processes.rs|src/processes/*)
            add_bins fleet processes worktrees save remove
            ;;
        src/add|src/add.rs|src/add/*)
            add_bins fleet add pairing remote
            ;;
        src/pair|src/pair.rs|src/pair/*)
            add_bins fleet pairing offer add remote
            ;;
        src/remote|src/remote.rs|src/remote/*|src/ssh.rs|src/worker|src/worker.rs|src/worker/*)
            add_bins fleet remote worker add pairing overview target attention sync
            ;;
        src/status.rs|src/measure|src/measure/*|src/overview.rs)
            add_bins fleet status overview history limits attention
            ;;
        src/monitor.rs|src/monitor|src/monitor/*)
            add_bins fleet monitor
            ;;
        src/sync.rs|src/apply|src/apply.rs|src/apply/*|src/plan.rs|src/rollback.rs|src/rollback/*|src/kept.rs|src/link.rs|src/inspect.rs|src/merged.rs)
            add_bins fleet sync apply recovery plan rollback target kept link merged
            ;;
        src/config|src/config/*)
            add_bins fleet config preferences share sync attention
            ;;
        src/git|src/git.rs|src/git/*)
            add_bins fleet git worktrees save remove projects attention
            ;;
        src/version.rs)
            add_bins fleet version
            ;;
        src/computer.rs)
            add_bins fleet computer
            ;;
        src/products.rs)
            add_bins fleet config share sync
            ;;
        src/explain.rs|src/hands.rs|src/look.rs)
            add_bins fleet operations save remove clean attention
            ;;
        src/attention.rs|src/attention/*)
            add_bins fleet attention
            ;;
        *)
            full_fallback=1
            break
            ;;
    esac
done
IFS=$old_ifs

if [ "$full_fallback" -eq 1 ]; then
    echo "ci/fast.sh --changed: shared files changed; running full fast suite."
    run_filter 'not test(/crash_test/)'
    exit 0
fi

if [ -z "$bins" ]; then
    echo "ci/fast.sh --changed: only documentation changed; skipping Rust tests."
    exit 0
fi

expr=""
for b in $bins; do
    if [ "$b" = "fleet" ]; then
        term="kind(lib) or kind(bin)"
    else
        term="binary($b)"
    fi
    if [ -z "$expr" ]; then
        expr="($term)"
    else
        expr="$expr or ($term)"
    fi
done

echo "ci/fast.sh --changed: running tests for:$bins"
run_filter "not test(/crash_test/) and ($expr)"
