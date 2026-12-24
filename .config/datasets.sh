#!/usr/bin/env bash
# The dataset cache and the repository guard of TS-30 Datasets
# (docs/technical-spec/quality-and-testing.md; rmp #108).
#
#     .config/datasets.sh fetch <dataset> [quick|full|monster]
#     .config/datasets.sh guard
#
# fetch downloads every file of <dataset> in tests/datasets/catalogue.json
# whose tier is at most the given one (default quick; full includes quick,
# monster includes both) into $LPG_DATASETS_DIR/<dataset>/ (default
# ~/.cache/lpg/datasets, persistent storage), never under the repository
# and never in /tmp/lpgram. Up to $LPG_FETCH_JOBS (default 4) files are
# downloaded at once with curl: a neutral User-Agent, no personal data, and
# a partial download (<name>.part) is resumed. Each file is checked against
# its catalogue size and checksum (sha1:… or sha256:…); a cached file that
# fails the check is removed and fetched again. A file whose checksum is
# still `sha256:pending` is downloaded and size-checked, its SHA-256 is
# printed to pin in the catalogue, and fetch exits 1: such a file is never
# reported as verified. Exits 0 only if every file was verified.
#
# guard fails (exit 1) if any file under the repository, tracked or not and
# ignored or not, has the name of a catalogue file, or lies in a directory
# named `datasets` and is neither the catalogue nor a source file of the
# harness (src/test_support/datasets/*.rs). Nested git worktrees are not
# entered. It needs no network.
#
# Needs bash, curl, jq, sha1sum, sha256sum and git.
set -euo pipefail
repo=$(cd "$(dirname "$0")/.." && pwd -P)
catalogue=$repo/tests/datasets/catalogue.json
user_agent="lpg-datasets/1"

die() {
    echo "datasets.sh: $*" >&2
    exit 2
}

# tiers TIER: the tiers a request for TIER covers, as a jq array.
tiers() {
    case $1 in
        quick) echo '["quick"]' ;;
        full) echo '["quick","full"]' ;;
        monster) echo '["quick","full","monster"]' ;;
        *) die "unknown tier: $1 (quick, full or monster)" ;;
    esac
}

# check FILE CHECKSUM SIZE: 0 if FILE has SIZE bytes and CHECKSUM; 1 if
# not; 3 if its size matches and its checksum is pending (the SHA-256 is
# printed).
check() {
    local file=$1 sum=$2 size=$3 algo=${2%%:*} want=${2#*:} got
    [[ $(stat -c %s "$file") == "$size" ]] || return 1
    case $algo in
        sha1) got=$(sha1sum "$file") ;;
        sha256) got=$(sha256sum "$file") ;;
        *) die "unknown checksum algorithm in $sum" ;;
    esac
    got=${got%% *}
    if [[ $want == pending ]]; then
        echo "PIN $(basename "${file%.part}") sha256:$got (size $size): set it as its checksum in tests/datasets/catalogue.json"
        return 3
    fi
    [[ $got == "$want" ]]
}

# fetch_one DIR NAME URL CHECKSUM SIZE: one file, as the header says.
fetch_one() {
    local dir=$1 name=$2 url=$3 sum=$4 size=$5 rc
    local dest=$dir/$name part=$dir/$name.part
    if [[ -e $dest ]]; then
        rc=0
        check "$dest" "$sum" "$size" || rc=$?
        case $rc in
            0) echo "cached   $name"; return 0 ;;
            3) return 3 ;;
            *) echo "corrupt  $name: fails its size or checksum; removed, fetching again"
               rm -f "$dest" ;;
        esac
    fi
    local attempt
    for attempt in 1 2; do
        # A partial file longer than the file cannot be resumed.
        if [[ -e $part && $(stat -c %s "$part") -gt $size ]]; then
            rm -f "$part"
        fi
        # A partial file of the full length needs no request: a range
        # request past its end would fail.
        if [[ -e $part && $(stat -c %s "$part") -eq $size ]]; then
            :
        elif ! curl --fail --location --silent --show-error --retry 3 \
            --user-agent "$user_agent" --continue-at - --output "$part" "$url"; then
            echo "FAILED   $name: download of $url" >&2
            return 1
        fi
        rc=0
        check "$part" "$sum" "$size" || rc=$?
        if [[ $rc == 0 || $rc == 3 ]]; then
            mv "$part" "$dest"
            [[ $rc == 0 ]] && echo "verified $name"
            return $rc
        fi
        # A corrupt partial file may have been resumed: start again once.
        rm -f "$part"
        echo "retry    $name: the download fails its size or checksum"
    done
    echo "FAILED   $name: the download fails its size or checksum" >&2
    return 1
}

fetch() {
    local dataset=${1:-} tier=${2:-quick}
    [[ -n $dataset ]] || die "usage: datasets.sh fetch <dataset> [quick|full|monster]"
    local base=${LPG_DATASETS_DIR:-$HOME/.cache/lpg/datasets}
    # Resolved before it is created, so a refused location is not made.
    base=$(realpath -m "$base")
    case $base/ in
        "$repo"/*) die "LPG_DATASETS_DIR ($base) is under the repository" ;;
        /tmp/lpgram/*) die "LPG_DATASETS_DIR ($base) is in /tmp/lpgram" ;;
    esac
    local list
    list=$(jq -r --arg d "$dataset" --argjson t "$(tiers "$tier")" \
        '.files[] | select(.dataset == $d and (.tier as $x | $t | index($x)))
         | [.name, .url, .checksum, (.size | tostring)] | @tsv' "$catalogue")
    [[ -n $list ]] || die "no file of dataset '$dataset' up to tier '$tier' in the catalogue"
    local dir=$base/$dataset
    mkdir -p "$dir"
    export -f check fetch_one die
    export user_agent
    local rc=0
    # One job per file; the exit status is 0 only if every job verified.
    printf '%s\n' "$list" | tr '\t' '\0' | tr '\n' '\0' |
        xargs -0 -n 4 -P "${LPG_FETCH_JOBS:-4}" bash -c 'fetch_one "$0" "$@"' "$dir" || rc=$?
    if [[ $rc != 0 ]]; then
        echo "fetch $dataset $tier: not every file was verified (see above)" >&2
        exit 1
    fi
    echo "fetch $dataset $tier: every file verified in $dir"
}

guard() {
    cd "$repo"
    local -A names=()
    local n
    while IFS= read -r n; do
        names[$n]=1
    done < <(jq -r '.files[].name' "$catalogue")
    local found=0 path base
    while IFS= read -r -d '' path; do
        base=${path##*/}
        if [[ -n $base && -n ${names[$base]:-} ]]; then
            echo "dataset guard: $path has the name of a catalogue file" >&2
            found=1
        # `target/` holds builds: those of the cargo profile `datasets`, and
        # the sources that `cargo package` copies.
        elif [[ /$path == */datasets/* && $path != tests/datasets/catalogue.json &&
            $path != target/* &&
            ! $path =~ ^src/test_support/datasets/[^/]+\.rs$ ]]; then
            echo "dataset guard: $path lies in a datasets directory" >&2
            found=1
        fi
    done < <(git ls-files -z --cached --others)
    if [[ $found != 0 ]]; then
        echo "dataset guard: FAILED: no dataset content may live in the repository (TS-30 Datasets)" >&2
        exit 1
    fi
    echo "dataset guard: passed"
}

case ${1:-} in
    fetch) shift; fetch "$@" ;;
    guard) guard ;;
    *) die "usage: datasets.sh fetch <dataset> [quick|full|monster] | datasets.sh guard" ;;
esac
