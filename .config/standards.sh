#!/usr/bin/env bash
# Downloads the electronic inserts of ISO/IEC 39075:2024 that tests read
# (TS-30; rmp #404) into docs/standards/iso-iec-39075/ed-1/, which git
# ignores. They are ISO's files, under ISO's terms (the README there), so
# neither the repository nor the package carries them. Each file is checked
# against the SHA-256 listed in that README; one already there and right is
# not downloaded again. Exits 0 only if every file is there and right.
#
#     .config/standards.sh
#
# Needs bash, curl and sha256sum.
set -euo pipefail
cd "$(dirname "$0")/../docs/standards/iso-iec-39075/ed-1"
base='https://standards.iso.org/iso-iec/39075/ed-1/en'
sums=$(grep -E '^[0-9a-f]{64}  ISO_IEC_39075' README.md)
[[ -n $sums ]] || { echo "standards.sh: no checksum in the README" >&2; exit 2; }
while read -r sum name; do
    right() { [[ -f $1 ]] && echo "$sum  $1" | sha256sum --check --status; }
    right "$name" && continue
    curl --fail --silent --show-error --location --retry 3 \
        --user-agent 'lpg (https://github.com/FlavioCFOliveira/lpg)' \
        --output "$name.part" "$base/$name"
    right "$name.part" || {
        echo "standards.sh: $name differs from the checksum in the README" >&2
        rm -f "$name.part"
        exit 1
    }
    mv "$name.part" "$name"
    echo "$name: downloaded"
done <<<"$sums"
