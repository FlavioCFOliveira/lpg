# shellcheck shell=bash
# Where the runners of this directory build (rmp #524). Each runner sources
# this file before it calls cargo.
#
# Two git worktrees that share one cargo configuration would build in one
# directory: their builds overwrite each other, and a test run may use the
# binary of the other tree. A worktree therefore gets a directory of its own,
# `<configured directory>/wt-<name of the worktree>`, exported as
# CARGO_TARGET_DIR. Nothing changes:
#
# * when CARGO_TARGET_DIR is set, or LPG_GATE_TARGET, which then is the
#   directory of every build: the caller's choice wins;
# * in the main checkout;
# * when the configured directory lies inside the worktree.
#
#     bash .config/target-dir.sh [MANIFEST]
#
# prints the directory that cargo builds the workspace of MANIFEST in (default:
# the crate's), for programs that are not shell scripts.

# target_of MANIFEST: that directory. Cargo reads its configuration from the
# current directory upwards, hence the change of directory.
target_of() {
    (cd "$(dirname "$1")" && cargo metadata --no-deps --offline --format-version 1) |
        sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p'
}

own_target() {
    if [[ -n ${CARGO_TARGET_DIR:-} ]]; then return 0; fi
    if [[ -n ${LPG_GATE_TARGET:-} ]]; then
        export CARGO_TARGET_DIR=$LPG_GATE_TARGET
        return 0
    fi
    local root git common configured
    root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)
    git=$(git -C "$root" rev-parse --path-format=absolute --git-dir 2>/dev/null) || return 0
    common=$(git -C "$root" rev-parse --path-format=absolute --git-common-dir)
    if [[ $git == "$common" ]]; then return 0; fi
    configured=$(target_of "$root/Cargo.toml")
    if [[ -z $configured ]]; then
        echo "target-dir: cargo metadata failed in $root" >&2
        return 1
    fi
    if [[ $configured == "$root"/* ]]; then return 0; fi
    # Git keeps these names unique in a repository.
    export CARGO_TARGET_DIR=$configured/wt-${git##*/}
}

own_target || exit 1
if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
    target_of "${1:-$(dirname "$0")/../Cargo.toml}"
fi
