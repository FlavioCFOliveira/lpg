#!/usr/bin/env bash
# nextest wrapper of the `stress` profile (TS-30 R7, rmp #20, #106): runs one
# test as LPG_STRESS_COPIES (default 16) concurrent copies of its process,
# each with its own root seed LPG_TEST_SEED, base + copy, in the
# framework's hexadecimal format, where the base is LPG_TEST_SEED if set (a
# ROOT seed, hexadecimal), else random (TS-30 Seed chain). Prints the
# seed of each copy; fails if any copy fails, printing that copy's output.
set -u
copies=${LPG_STRESS_COPIES:-16}
if [ -n "${LPG_TEST_SEED:-}" ]; then
    case "$LPG_TEST_SEED" in
        *:*) echo "stress: LPG_TEST_SEED must be a ROOT seed, not ROOT:TEST" >&2; exit 2 ;;
    esac
    base=$((16#$LPG_TEST_SEED))
else
    base=$(od -An -N4 -tu4 /dev/urandom | tr -d ' ')
fi
seed() { printf '%X' $((base + $1)); }
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
pids=()
for i in $(seq 0 $((copies - 1))); do
    LPG_TEST_SEED=$(seed "$i") "$@" >"$out/$i" 2>&1 &
    pids+=($!)
done
failed=0
for i in $(seq 0 $((copies - 1))); do
    if wait "${pids[$i]}"; then
        echo "copy $i passed with LPG_TEST_SEED=$(seed "$i")"
    else
        failed=$((failed + 1))
        echo "copy $i FAILED with LPG_TEST_SEED=$(seed "$i"):"
        cat "$out/$i"
    fi
done
echo "stress: $copies copies, LPG_TEST_SEED $(seed 0) to $(seed $((copies - 1))), $failed failed"
exit $((failed > 0))
