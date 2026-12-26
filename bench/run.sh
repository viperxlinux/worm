#!/bin/bash
# Time every benchmark on the bytecode VM and on the reference tree walker
# (best of 3, in milliseconds). Build first: cargo build --release
cd "$(dirname "$0")"
W=${W:-../target/release/worm}
best() {
    local b=999999
    for _ in 1 2 3; do
        local s=$(date +%s%N)
        "$@" >/dev/null 2>&1
        local e=$(date +%s%N)
        local d=$(((e - s) / 1000000))
        [ $d -lt $b ] && b=$d
    done
    echo $b
}
for f in *.worm; do
    tree=$(best $W run $f --tree)
    vm=$(best $W run $f)
    printf "%-14s tree=%5d ms  vm=%5d ms  x%s\n" $f $tree $vm $(echo "scale=1; $tree / ($vm + 0.0001)" | bc)
done
