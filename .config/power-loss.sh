#!/usr/bin/env bash
# Power-loss verification of lpg on ext4 and XFS (TS-30 "Power loss"; rmp
# #383). Each pair of a file system and a workload runs in a virtual machine
# of its own, so it needs no root on the host and no real device: the guest
# records every block write below the file system with dm-log-writes, then
# rebuilds the device flush by flush and verifies the database at each one
# (tools/power-loss).
#
#     .config/power-loss.sh [--fs ext4|xfs] [--workload NAME] [--seed N]
#
# Workloads: commits, spill, checkpoint, load, backup; all by default, on
# both file systems. The seed (default: random, printed) selects the writes
# that torn states keep, and an even one closes the database at the end.
#
# LPG_POWER_DIR     where the disk images go: about 10 GB, on a disk, not on a
#                   RAM-backed file system (default: a directory under
#                   LPG_LAB_EXT4); deleted at the end of each run.
# LPG_POWER_KERNEL  the kernel image, of the running kernel's version, whose
#                   modules it uses (default: /boot/vmlinuz-$(uname -r)).
#                   Distributions let only root read it; without root, take
#                   it from the package:
#                   apt-get download linux-image-$(uname -r) &&
#                   dpkg-deb -x linux-image-*.deb DIR
#
# LPG_POWER_PREBUILT  set to use the tools/power-loss binary already built.
# LPG_POWER_TIMEOUT   seconds per machine (default 3600).
# LPG_POWER_LOGS      a directory for the consoles of failed machines.
#
# Needs qemu-system-x86_64, busybox (static), dmsetup, mkfs.ext4,
# mkfs.xfs, cpio and zstd; access to /dev/kvm makes it many times faster.
# Exits 0 only if every point of every run passed.
set -euo pipefail
cd "$(dirname "$0")/.."
fss=(ext4 xfs)
workloads=(commits spill checkpoint load backup)
seed=$(od -An -N4 -tu4 /dev/urandom | tr -d ' ')
while [[ $# -gt 0 ]]; do
    [[ $# -ge 2 ]] || { echo "power-loss: $1 needs a value" >&2; exit 64; }
    case $1 in
        --fs) fss=("$2") ;;
        --workload) workloads=("$2") ;;
        --seed) seed=$2 ;;
        *) echo "power-loss: unknown option $1" >&2; exit 64 ;;
    esac
    shift 2
done
release=$(uname -r)
kernel=${LPG_POWER_KERNEL:-/boot/vmlinuz-$release}
base=${LPG_POWER_DIR:-${LPG_LAB_EXT4:?set LPG_LAB_EXT4 or LPG_POWER_DIR}}
[[ -r $kernel ]] || { echo "power-loss: $kernel is not readable (see LPG_POWER_KERNEL)" >&2; exit 66; }
if [[ -r /dev/kvm && -w /dev/kvm ]]; then
    accel=(-accel kvm -cpu host)
else
    accel=(-accel tcg,thread=multi -cpu max)
    echo "power-loss: no access to /dev/kvm (group kvm): emulating the processor, many times slower" >&2
fi
PATH=$PATH:/usr/sbin:/sbin
for tool in qemu-system-x86_64 busybox dmsetup mkfs.ext4 mkfs.xfs cpio zstd modinfo; do
    command -v "$tool" >/dev/null || { echo "power-loss: $tool is missing" >&2; exit 69; }
done

[[ -n ${LPG_POWER_PREBUILT:-} ]] || cargo build --release --manifest-path tools/power-loss/Cargo.toml
target=$(cargo metadata --format-version 1 --no-deps --manifest-path tools/power-loss/Cargo.toml |
    sed 's/.*"target_directory":"\([^"]*\)".*/\1/')

dir=$(mktemp -d "$base/power-loss.XXXXXX")
trap 'rm -rf "$dir"' EXIT

# The guest's root file system: the tools, their libraries, the modules.
root=$dir/root
mkdir -p "$root"/{bin,dev,etc,lib,lib64,mnt/work,mnt/check,modules,proc,sys,tmp}
cp "$(command -v busybox)" "$root/bin/busybox"
for tool in dmsetup mkfs.ext4 mkfs.xfs "$target/release/power-loss"; do
    path=$(command -v "$tool")
    cp -L "$path" "$root/bin/"
    ldd "$path" | grep -o '/[^ ]*' | while read -r lib; do
        mkdir -p "$root$(dirname "$lib")"
        cp -L "$lib" "$root$lib"
    done
done
[[ -e /etc/mke2fs.conf ]] && cp /etc/mke2fs.conf "$root/etc/"
# Each module after those it depends on.
modules=()
add_module() {
    local name=$1 file dep
    file=$(modinfo -k "$release" -F filename "$name")
    [[ $file == "(builtin)" || " ${modules[*]} " == *" $name "* ]] && return
    for dep in $(modinfo -k "$release" -F depends "$name" | tr ',' ' '); do add_module "$dep"; done
    case $file in
        *.zst) zstd -qdc "$file" ;;
        *.xz) xz -dc "$file" ;;
        *) cat "$file" ;;
    esac >"$root/modules/$name.ko"
    modules+=("$name")
}
for m in ext4 xfs dm-log-writes dm-snapshot; do add_module "$m"; done
cat >"$root/init" <<EOF
#!/bin/busybox sh
/bin/busybox --install -s /bin
export PATH=/bin DM_DISABLE_UDEV=1 RUST_BACKTRACE=1
mount -t proc proc /proc
mount -t sysfs sys /sys
mount -t devtmpfs dev /dev
mount -t tmpfs tmp /tmp
for m in ${modules[*]}; do insmod /modules/\$m.ko || echo "FAILED: module \$m"; done
power-loss guest \$(sed 's/.*power_loss=\([^ ]*\).*/\1/; s/,/ /g' /proc/cmdline)
echo "GUEST END \$?"
poweroff -f
EOF
chmod +x "$root/init"
(cd "$root" && find . | cpio -o -H newc --quiet | zstd -q -3 >"$dir/initrd")

echo "power-loss: kernel $release, seed $seed, images in $dir"
failed=0
for fs in "${fss[@]}"; do
    for w in "${workloads[@]}"; do
        rm -f "$dir"/*.img
        truncate -s 6G "$dir/data.img" "$dir/replay.img" "$dir/cow.img"
        truncate -s 24G "$dir/log.img"
        drives=()
        # `unsafe`: the host may cache; the guest's log alone decides what a
        # power cut keeps, and the images are thrown away.
        for d in data log replay cow; do
            drives+=(-drive "file=$dir/$d.img,format=raw,if=virtio,cache=unsafe,discard=ignore")
        done
        out=$dir/console
        timeout "${LPG_POWER_TIMEOUT:-3600}" qemu-system-x86_64 "${accel[@]}" -smp 8 -m 3G \
            -nodefaults -no-user-config -no-reboot -display none -serial "file:$out" \
            -kernel "$kernel" -initrd "$dir/initrd" "${drives[@]}" \
            -append "console=ttyS0 quiet panic=-1 power_loss=$fs,$w,$seed" || true
        tr -d '\r' <"$out" | grep -aE '^(RESULT|POINT|FAILED|GUEST)|panicked|Kernel panic|BUG:' || true
        if tr -d '\r' <"$out" | grep -qa '^GUEST END 0$'; then
            echo "$fs $w: passed"
        else
            failed=$((failed + 1))
            echo "$fs $w: FAILED"
            [[ -n ${LPG_POWER_LOGS:-} ]] && cp "$out" "$LPG_POWER_LOGS/$fs-$w.console"
        fi
    done
done
echo "power-loss: $failed failed, seed $seed"
exit $((failed > 0))
