#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

LU="${LU_BIN:-$TMP/lu}"
if [ ! -x "$LU" ]; then
    cc -std=gnu11 -O2 -pthread "$ROOT/bootstrap/lu.c" -o "$LU"
fi

time_ms() {
    python3 -c '
import subprocess, sys, time
t0 = time.perf_counter()
r = subprocess.run(sys.argv[1:], capture_output=True, text=True, check=True)
dt = (time.perf_counter() - t0) * 1000.0
print(f"{dt:.1f} ms (out={r.stdout.strip()})")
' "$@"
}

echo "=== Building benchmarks ==="
LU_CFLAGS="-O2" "$LU" build "$ROOT/benchmarks/fib.lu" -o "$TMP/fib_lu_c"
LU_CFLAGS="-O2" "$LU" build --llvm "$ROOT/benchmarks/fib.lu" -o "$TMP/fib_lu_ll"
cc -O2 "$ROOT/benchmarks/fib.c" -o "$TMP/fib_c"

LU_CFLAGS="-O2" "$LU" build "$ROOT/benchmarks/sieve.lu" -o "$TMP/sieve_lu_c"
LU_CFLAGS="-O2" "$LU" build --llvm "$ROOT/benchmarks/sieve.lu" -o "$TMP/sieve_lu_ll"
cc -O2 "$ROOT/benchmarks/sieve.c" -o "$TMP/sieve_c"

LU_CFLAGS="-O2" "$LU" build "$ROOT/benchmarks/fanout.lu" -o "$TMP/fanout_lu_c"

echo ""
echo "=== Results ==="
printf "fib(38)       Lu (C11 -O2):  "; time_ms "$TMP/fib_lu_c"
printf "fib(38)       Lu (LLVM -O2): "; time_ms "$TMP/fib_lu_ll"
printf "fib(38)       C  (cc -O2):   "; time_ms "$TMP/fib_c"
printf "sieve(1M)     Lu (C11 -O2):  "; time_ms "$TMP/sieve_lu_c"
printf "sieve(1M)     Lu (LLVM -O2): "; time_ms "$TMP/sieve_lu_ll"
printf "sieve(1M)     C  (cc -O2):   "; time_ms "$TMP/sieve_c"
printf "fanout(2000)  Lu (C11 -O2):  "; time_ms "$TMP/fanout_lu_c"
