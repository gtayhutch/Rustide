#!/usr/bin/env bash
# Run after inventorying the locked graph. Do not overlap with other tests.
set -euo pipefail
export RUSTIDE_EDITOR_BUDGETS=${RUSTIDE_EDITOR_BUDGETS:-report}
flags=(--release --locked --offline)
serial=(--nocapture --test-threads=1)

# Preserve the raw samples in the job log. A renamed test or missing series
# must not silently pass just because cargo accepts zero matching tests.
{
    cargo test "${flags[@]}" --test search -- "${serial[@]}" --exact \
        four_mib_search_fixture navigation_alongside_checkpoints &&
    cargo test "${flags[@]}" --lib four_busy_tabs_navigation_profile -- "${serial[@]}"
} 2>&1 | awk '
    {print}
    /^editor_budget / {
        if (NF != 8 || seen[$3]++) exit 1
        count++
        sub(/\r$/, "")
        for (i = 2; i <= NF; i++) sub(/^[^=]*=/, "", $i)
        rows[count] = sprintf("| %s | %d | %.3f | %.3f | %d | %s |", $3, $4, $5/1e6, $6/1e6, $7, $8)
    }
    END {
        if (count != 11) {
            print "Expected 11 distinct editor budget results, received " count+0
            exit 1
        }
        table = "### Offline editor timings (ms)\n\n| Metric | Samples | Median | Max | Median limit | Result |\n|---|---:|---:|---:|---:|---|"
        for (i = 1; i <= count; i++) table = table "\n" rows[i]
        print table
        summary = ENVIRON["GITHUB_STEP_SUMMARY"]
        if (summary != "") print table >> summary
    }'
