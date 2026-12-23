#!/usr/bin/env bash
# Run after inventorying the locked graph. Do not overlap with other tests.
set -euo pipefail
export RUSTIDE_EDITOR_BUDGETS=${RUSTIDE_EDITOR_BUDGETS:-report}
flags=(-p rustide-editor --release --locked --offline)
serial=(--nocapture --test-threads=1)
rounds=${RUSTIDE_EDITOR_ROUNDS:-1}
[[ $rounds == 1 || $rounds == 3 ]] || { echo 'Choose one or three rounds.' >&2; exit 1; }

# Preserve the raw samples in the job log. A renamed test or missing series
# must not silently pass just because cargo accepts zero matching tests.
{
    for ((run=1; run<=rounds; run++)); do
        echo "editor_round $run"
        cargo test "${flags[@]}" --test search -- "${serial[@]}" --exact \
            four_mib_search_fixture navigation_alongside_checkpoints || exit 1
        cargo test "${flags[@]}" --lib four_busy_tabs_navigation_profile -- "${serial[@]}" || exit 1
    done
} 2>&1 | awk -v rounds="$rounds" '
    /^editor_round / { run = $2 }
    /^::warning::/ { print "Per-run review: " substr($0, 12); next }
    {print}
    /^editor_budget / {
        sub(/\r$/, "")
        if (NF != 8 || run < 1 || run > rounds) exit 1
        for (i = 2; i <= NF; i++) sub(/^[^=]*=/, "", $i)
        key = $3
        if (++seen[key] != run || ($8 != "pass" && $8 != "review")) exit 1
        if (run == 1) {
            order[++count] = key
            samples[key] = $4
            limit[key] = $7
        }
        if ($4 != samples[key] || $7 != limit[key]) exit 1
        if ($8 == "review") misses[key]++
        if ($6+0 > peak[key]) peak[key] = $6+0
        medians[key] = medians[key] sprintf("%s%.3f", run == 1 ? "" : " / ", $5/1e6)
    }
    END {
        if (count != 11) {print "Expected 11 distinct editor metrics"; exit 1}
        table = "### Offline editor timings (ms)\n\n| Metric | Samples per run | Medians | Max | Median limit | Over limit |\n|---|---:|---:|---:|---:|---:|"
        for (i = 1; i <= count; i++) {
            key = order[i]
            if (seen[key] != rounds) {print "Incomplete series for " key; exit 1}
            table = table sprintf("\n| %s | %d | %s | %.3f | %d | %d/%d |", key, samples[key], medians[key], peak[key]/1e6, limit[key], misses[key], rounds)
            if (misses[key]) print "::warning::" key " exceeded " limit[key] " ms in " misses[key] " of " rounds " runs"
        }
        print table
        summary = ENVIRON["GITHUB_STEP_SUMMARY"]
        if (summary != "") print table >> summary
    }'
